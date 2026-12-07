//! The "can only tighten" rule.
//!
//! Every change to an item or to the settings is classified. A change that
//! might let the user reach something they could not reach before is a
//! `Loosen`; anything the classifier cannot prove harmless is also `Loosen`.
//! Loosening needs the relevant lock open; tightening never does.

use std::collections::BTreeSet;

use jiff::Timestamp;

use crate::item::{AppAction, BlockItem, BreakRule, ItemKind, PrivateWindows, Settings, WebAction};
use crate::lock::Lock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Change {
    Neutral,
    Tighten,
    Loosen,
}

impl Change {
    fn join(self, other: Self) -> Self {
        self.max(other)
    }
}

/// Adding to a "more blocked" set tightens; removing loosens.
fn grow_set<T: Ord>(old: &BTreeSet<T>, new: &BTreeSet<T>) -> Change {
    if old == new {
        Change::Neutral
    } else if new.is_superset(old) {
        Change::Tighten
    } else {
        Change::Loosen
    }
}

/// Adding to an exception set loosens; removing tightens.
fn shrink_set<T: Ord>(old: &BTreeSet<T>, new: &BTreeSet<T>) -> Change {
    if old == new {
        Change::Neutral
    } else if new.is_subset(old) {
        Change::Tighten
    } else {
        Change::Loosen
    }
}

fn flag(old: bool, new: bool) -> Change {
    match (old, new) {
        (a, b) if a == b => Change::Neutral,
        (false, true) => Change::Tighten,
        _ => Change::Loosen,
    }
}

/// On/off settings where "on" is stricter.
fn flags_change(old: &BlockItem, new: &BlockItem) -> Change {
    flag(old.image_blur, new.image_blur).join(flag(
        old.close_terminal_programs,
        new.close_terminal_programs,
    ))
}

fn opt_time_later_is_tighter(old: Option<Timestamp>, new: Option<Timestamp>) -> Change {
    // `None` means "never ends", the tightest.
    match (old, new) {
        (a, b) if a == b => Change::Neutral,
        (_, None) => Change::Tighten,
        (None, Some(_)) => Change::Loosen,
        (Some(a), Some(b)) => {
            if b >= a {
                Change::Tighten
            } else {
                Change::Loosen
            }
        }
    }
}

fn lock_change(old: Option<&Lock>, new: Option<&Lock>) -> Change {
    match (old, new) {
        (None, None) => Change::Neutral,
        (None, Some(_)) => Change::Tighten,
        (Some(_), None) => Change::Loosen,
        (Some(a), Some(b)) => {
            // Kinds compare as a set: adding one tightens, dropping or
            // replacing one loosens, and a kind kept follows its own rules
            // (see `Lock::stronger_or_equal`).
            if Lock::same_kinds(a, b) && a.hold_while_active == b.hold_while_active {
                Change::Neutral
            } else if Lock::stronger_or_equal(b, a) {
                Change::Tighten
            } else {
                Change::Loosen
            }
        }
    }
}

/// Breaks: fewer, shorter breaks behind a longer code tighten.
fn breaks_change(old: Option<&BreakRule>, new: Option<&BreakRule>) -> Change {
    match (old, new) {
        (None, None) => Change::Neutral,
        (Some(_), None) => Change::Tighten,
        (None, Some(_)) => Change::Loosen,
        (Some(o), Some(n)) if o == n => Change::Neutral,
        (Some(o), Some(n)) => {
            // Earning a break takes longer (0 = never) is stricter.
            let earn_stricter =
                n.earn_every == 0 || (o.earn_every != 0 && n.earn_every >= o.earn_every);
            if n.minutes <= o.minutes
                && n.per_day <= o.per_day
                && n.code_chars >= o.code_chars
                && earn_stricter
            {
                Change::Tighten
            } else {
                Change::Loosen
            }
        }
    }
}

/// The times an allowance is limited to (`allowance_during`): fewer times
/// tighten (`None` = all of the item's times, the most). Only judged when
/// both sides have an allowance; a change to or from no allowance is
/// judged by the allowance itself.
fn allowance_during_change(old: &BlockItem, new: &BlockItem, now: &jiff::Zoned) -> Change {
    use crate::allowance::Allowance;
    use crate::schedule::Schedule;
    if old.allowance == Allowance::None || new.allowance == Allowance::None {
        return Change::Neutral;
    }
    match (&old.allowance_during, &new.allowance_during) {
        (a, b) if a == b => Change::Neutral,
        (_, None) => Change::Loosen,
        (None, Some(_)) => Change::Tighten,
        (Some(a), Some(b)) => {
            if Schedule::Weekly(a.clone()).is_superset_of(&Schedule::Weekly(b.clone()), now) {
                Change::Tighten
            } else {
                Change::Loosen
            }
        }
    }
}

/// Re-entry waits: adding one, a longer wait, a bigger increment, or
/// counting per day instead of per time slot tighten; anything else that
/// changes them loosens. Only judged when both sides have an allowance (a
/// change to or from no allowance is judged by the allowance itself).
fn reentry_change(old: &BlockItem, new: &BlockItem) -> Change {
    use crate::allowance::Allowance;
    if old.allowance == Allowance::None || new.allowance == Allowance::None {
        return Change::Neutral;
    }
    match (&old.reentry, &new.reentry) {
        (None, None) => Change::Neutral,
        (Some(a), Some(b)) if a == b => Change::Neutral,
        (None, Some(_)) => Change::Tighten,
        (Some(_), None) => Change::Loosen,
        (Some(a), Some(b)) => {
            if b.is_at_least(a) {
                Change::Tighten
            } else {
                Change::Loosen
            }
        }
    }
}

/// Turning a switched-off item back on: adding it, or more days and times,
/// tighten; removing it, fewer, or other changes loosen.
fn reenable_change(old: &BlockItem, new: &BlockItem) -> Change {
    let norm = |r: &Option<crate::item::Reenable>| {
        r.clone().map(|mut r| {
            r.normalize();
            r
        })
    };
    match (norm(&old.reenable), norm(&new.reenable)) {
        (None, None) => Change::Neutral,
        (Some(a), Some(b)) if a == b => Change::Neutral,
        (None, Some(_)) => Change::Tighten,
        (Some(_), None) => Change::Loosen,
        (Some(a), Some(b)) => {
            if b.covers(&a) {
                Change::Tighten
            } else {
                Change::Loosen
            }
        }
    }
}

/// Apps: a blocklist, except on a Monk-mode focus item where they are an
/// allowlist.
fn apps_change(old: &BlockItem, new: &BlockItem) -> Change {
    let list = if new.kind == ItemKind::Focus && new.monk_apps && old.monk_apps {
        // An allowlist: fewer apps is stricter.
        shrink_set(&old.apps, &new.apps)
    } else {
        grow_set(&old.apps, &new.apps)
    };
    let mode = if new.kind == ItemKind::Focus {
        flag(old.monk_apps, new.monk_apps)
    } else {
        Change::Neutral
    };
    list.join(mode)
}

/// Classify replacing `old` by `new` (same id). Lock *state* is ignored: the
/// daemon carries it over and clients cannot set it. `tz` is the local time
/// zone, in which a schedule's calendar dates are read.
pub fn classify_item_update(
    old: &BlockItem,
    new: &BlockItem,
    now: Timestamp,
    tz: &jiff::tz::TimeZone,
) -> Change {
    if old.kind != new.kind {
        return Change::Loosen;
    }
    let web = match new.kind {
        ItemKind::Blocker => grow_set(&old.web.block, &new.web.block)
            .join(shrink_set(&old.web.allow, &new.web.allow))
            .join(grow_set(&old.web.keywords, &new.web.keywords))
            .join(grow_set(&old.web.presets, &new.web.presets))
            .join(grow_set(
                &old.web.youtube_channels,
                &new.web.youtube_channels,
            ))
            .join(allowlist_change(
                &old.web.youtube_allow,
                &new.web.youtube_allow,
            )),
        // Focus items only use the allowlist.
        ItemKind::Focus => shrink_set(&old.web.allow, &new.web.allow),
    };
    let schedule = if old.schedule == new.schedule {
        Change::Neutral
    } else if new
        .schedule
        .is_superset_of(&old.schedule, &now.to_zoned(tz.clone()))
    {
        Change::Tighten
    } else {
        Change::Loosen
    };
    let allowance = if old.allowance == new.allowance {
        Change::Neutral
    } else if new.allowance.is_at_most(&old.allowance) {
        Change::Tighten
    } else {
        Change::Loosen
    };
    let paused = {
        let old_p = old.paused_until.filter(|p| *p > now);
        let new_p = new.paused_until.filter(|p| *p > now);
        match (old_p, new_p) {
            (a, b) if a == b => Change::Neutral,
            (_, None) => Change::Tighten,
            (None, Some(_)) => Change::Loosen,
            (Some(a), Some(b)) => {
                if b <= a {
                    Change::Tighten
                } else {
                    Change::Loosen
                }
            }
        }
    };
    let web_action = match (old.web_action, new.web_action) {
        (a, b) if a == b => Change::Neutral,
        (_, WebAction::Redirect) => Change::Tighten,
        _ => Change::Loosen,
    };
    // Closing is the strictest; "auto" closes all but title matches.
    let app_action = match (old.app_action, new.app_action) {
        (a, b) if a == b => Change::Neutral,
        (_, AppAction::Close) | (AppAction::Minimize, AppAction::Auto) => Change::Tighten,
        _ => Change::Loosen,
    };
    // A prompt adds friction in front of an allowance (a time allowance or
    // an unlimited one, so unlimited with a prompt is stricter than
    // without); on an item that blocks the whole time it does nothing (the
    // stricter rule wins). The allowance change itself is judged
    // separately, with unlimited the loosest of all.
    let had_time = old.allowance != crate::allowance::Allowance::None;
    let has_time = new.allowance != crate::allowance::Allowance::None;
    let prompt = match (
        had_time.then_some(&old.prompt),
        has_time.then_some(&new.prompt),
    ) {
        (None, _) | (_, None) => Change::Neutral,
        (Some(a), Some(b)) => match (a, b) {
            (a, b) if a == b => Change::Neutral,
            (None, Some(_)) => Change::Tighten,
            (Some(a), Some(b)) if b.is_at_most(a) => Change::Tighten,
            _ => Change::Loosen,
        },
    };
    flag(old.enabled, new.enabled)
        .join(web)
        .join(prompt)
        .join(web_action)
        .join(app_action)
        .join(apps_change(old, new))
        .join(breaks_change(old.breaks.as_ref(), new.breaks.as_ref()))
        .join(flag(new.writer, old.writer))
        .join(schedule)
        .join(allowance)
        .join(allowance_during_change(old, new, &now.to_zoned(tz.clone())))
        .join(reentry_change(old, new))
        .join(reenable_change(old, new))
        .join(opt_time_later_is_tighter(old.ends_at, new.ends_at))
        .join(paused)
        .join(lock_change(old.lock.as_ref(), new.lock.as_ref()))
        .join(crate::place::places_change(&old.places, &new.places))
        .join(flags_change(old, new))
        // More ways to turn on only tighten; dropping one loosens.
        .join(if old.autostart == new.autostart {
            Change::Neutral
        } else if old.autostart.iter().all(|a| new.autostart.contains(a)) {
            Change::Tighten
        } else {
            Change::Loosen
        })
}

fn image_filter_change(old: &crate::item::ImageFilter, new: &crate::item::ImageFilter) -> Change {
    if old == new {
        return Change::Neutral;
    }
    if !old.enabled {
        // Anything about a filter that was off only tightens.
        return Change::Tighten;
    }
    if !new.enabled {
        return Change::Loosen;
    }
    // Same backend and model: lower threshold, battery pause off and a
    // bigger cloud budget each blur more; "always" is more than "with
    // blocks".
    let same_source = old.backend == new.backend && old.model == new.model;
    let tighter = same_source
        && (old.only_with_blocks || !new.only_with_blocks)
        && new.threshold <= old.threshold
        && (old.pause_on_battery || !new.pause_on_battery)
        && (old.daily_cloud_limit != 0
            && (new.daily_cloud_limit == 0 || new.daily_cloud_limit >= old.daily_cloud_limit)
            || old.daily_cloud_limit == new.daily_cloud_limit);
    if tighter {
        Change::Tighten
    } else {
        Change::Loosen
    }
}

/// Classify a settings change. The protection lock's own state is ignored.
pub fn classify_settings_update(old: &Settings, new: &Settings) -> Change {
    let private = match (old.private_windows, new.private_windows) {
        (a, b) if a == b => Change::Neutral,
        (PrivateWindows::WithExtension, PrivateWindows::Disabled) => Change::Tighten,
        _ => Change::Loosen,
    };
    let warn = if old.warn_before_block_minutes == new.warn_before_block_minutes {
        Change::Neutral
    } else {
        Change::Tighten
    };
    lock_change(old.protection_lock.as_ref(), new.protection_lock.as_ref())
        // An extra way to open every lock is a loosening.
        .join(flag(new.friend_is_master, old.friend_is_master))
        .join(flag(old.extension_enforcement, new.extension_enforcement))
        .join(private)
        .join(flag(old.block_file_urls, new.block_file_urls))
        .join(flag(old.safe_search, new.safe_search))
        .join(flag(old.family_dns, new.family_dns))
        .join(grow_set(&old.packs, &new.packs))
        // Removing or changing a list's address could weaken blocks using it.
        .join(grow_set(&old.custom_lists, &new.custom_lists))
        .join(image_filter_change(&old.image_filter, &new.image_filter))
        .join(warn)
        .join(stricter_limit(
            old.pause_limit_per_day,
            new.pause_limit_per_day,
        ))
        .join(more(old.pause_delay_secs, new.pause_delay_secs))
        .join(flag(old.block_tamper_tools, new.block_tamper_tools))
        .join(match new.web_apps.cmp(&old.web_apps) {
            std::cmp::Ordering::Equal => Change::Neutral,
            std::cmp::Ordering::Greater => Change::Tighten,
            std::cmp::Ordering::Less => Change::Loosen,
        })
        .join(shrink_set(&old.web_app_exceptions, &new.web_app_exceptions))
        .join(allowlist_change(
            &old.allowed_browsers,
            &new.allowed_browsers,
        ))
        // Moving the first day of the week moves when weekly allowances
        // renew (the daemon also refuses it while a rule with one is
        // locked).
        .join(if new.week_starts_on == old.week_starts_on {
            Change::Neutral
        } else {
            Change::Loosen
        })
        .join(if new.min_intent_chars >= old.min_intent_chars {
            if new.min_intent_chars == old.min_intent_chars {
                Change::Neutral
            } else {
                Change::Tighten
            }
        } else {
            Change::Loosen
        })
}

/// An allowlist that, once set, blocks everything not on it: setting one
/// or shrinking it tightens; clearing or growing it loosens.
fn allowlist_change(
    old: &std::collections::BTreeSet<String>,
    new: &std::collections::BTreeSet<String>,
) -> Change {
    if old == new {
        Change::Neutral
    } else if old.is_empty() || (!new.is_empty() && new.is_subset(old)) {
        Change::Tighten
    } else {
        Change::Loosen
    }
}

/// A higher number is stricter.
fn more(old: u32, new: u32) -> Change {
    match new.cmp(&old) {
        std::cmp::Ordering::Equal => Change::Neutral,
        std::cmp::Ordering::Greater => Change::Tighten,
        std::cmp::Ordering::Less => Change::Loosen,
    }
}

/// A limit where 0 means none: a lower non-zero number is stricter.
fn stricter_limit(old: u32, new: u32) -> Change {
    let key = |v: u32| if v == 0 { u32::MAX } else { v };
    more(key(new), key(old))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn break_rules() {
        let r = |m, n, c| {
            Some(BreakRule {
                minutes: m,
                per_day: n,
                code_chars: c,
                earn_every: 0,
            })
        };
        let rule = |x: Option<BreakRule>| x;
        let earn = |e| {
            Some(BreakRule {
                minutes: 5,
                per_day: 1,
                code_chars: 0,
                earn_every: e,
            })
        };
        assert_eq!(
            breaks_change(earn(0).as_ref(), earn(30).as_ref()),
            Change::Loosen
        );
        assert_eq!(
            breaks_change(earn(30).as_ref(), earn(60).as_ref()),
            Change::Tighten
        );
        assert_eq!(
            breaks_change(earn(30).as_ref(), earn(0).as_ref()),
            Change::Tighten
        );
        assert_eq!(
            breaks_change(None, rule(r(5, 3, 0)).as_ref()),
            Change::Loosen
        );
        assert_eq!(
            breaks_change(rule(r(5, 3, 0)).as_ref(), None),
            Change::Tighten
        );
        assert_eq!(
            breaks_change(r(5, 3, 0).as_ref(), r(5, 2, 40).as_ref()),
            Change::Tighten
        );
        assert_eq!(
            breaks_change(r(5, 3, 40).as_ref(), r(5, 3, 10).as_ref()),
            Change::Loosen
        );
        assert_eq!(
            breaks_change(r(5, 3, 40).as_ref(), r(10, 3, 40).as_ref()),
            Change::Loosen
        );
    }

    #[test]
    fn protection_settings() {
        use crate::item::WebApps;
        let a = Settings::default();
        let mut b = a.clone();
        b.block_tamper_tools = true;
        b.web_apps = WebApps::Warn;
        assert_eq!(classify_settings_update(&a, &b), Change::Tighten);
        assert_eq!(classify_settings_update(&b, &a), Change::Loosen);
        let mut c = b.clone();
        c.web_app_exceptions.insert("steam".into());
        assert_eq!(classify_settings_update(&b, &c), Change::Loosen);
        let mut d = b.clone();
        d.allowed_browsers.insert("brave".into());
        assert_eq!(classify_settings_update(&b, &d), Change::Tighten);
        let mut e = d.clone();
        e.allowed_browsers.insert("firefox".into());
        assert_eq!(classify_settings_update(&d, &e), Change::Loosen);
        assert_eq!(classify_settings_update(&d, &b), Change::Loosen);
    }

    #[test]
    fn youtube_allowlist() {
        let set = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect();
        assert_eq!(allowlist_change(&set(&[]), &set(&["@a"])), Change::Tighten);
        assert_eq!(
            allowlist_change(&set(&["@a", "@b"]), &set(&["@a"])),
            Change::Tighten
        );
        assert_eq!(
            allowlist_change(&set(&["@a"]), &set(&["@a", "@b"])),
            Change::Loosen
        );
        assert_eq!(allowlist_change(&set(&["@a"]), &set(&[])), Change::Loosen);
    }

    #[test]
    fn pause_friction() {
        assert_eq!(stricter_limit(0, 3), Change::Tighten);
        assert_eq!(stricter_limit(3, 2), Change::Tighten);
        assert_eq!(stricter_limit(3, 0), Change::Loosen);
        assert_eq!(stricter_limit(3, 5), Change::Loosen);
        assert_eq!(stricter_limit(0, 0), Change::Neutral);
        assert_eq!(more(0, 60), Change::Tighten);
        assert_eq!(more(60, 0), Change::Loosen);
    }
    use crate::allowance::Allowance;
    use crate::engine::{
        ItemStatus, PageVerdict, PresetLibrary, evaluate, item_status, page_verdict,
    };
    use crate::item::{ItemId, State};
    use crate::schedule::{Schedule, TimeRange, WeekSchedule};
    use crate::web::{Page, WebPattern};
    use crate::{AppPattern, UsageLedger};
    use jiff::Zoned;
    use jiff::tz::TimeZone;
    use proptest::prelude::*;

    fn wp(s: &str) -> WebPattern {
        WebPattern::parse(s).unwrap_or_else(|e| unreachable!("{e}"))
    }
    fn now() -> Timestamp {
        Timestamp::from_second(1_800_000_000).unwrap_or(Timestamp::UNIX_EPOCH)
    }

    #[test]
    fn prompts() {
        let now = Timestamp::UNIX_EPOCH;
        let p = |wait, max| crate::item::Prompt {
            wait_secs: wait,
            ask_intent: true,
            max_minutes: max,
            per_day: 0,
            cooldown_secs: 0,
        };
        let mut a = BlockItem::new(ItemId(1), "a");
        let mut b = a.clone();
        b.prompt = Some(p(10, 15));
        // Blocked the whole time: a prompt changes nothing.
        assert_eq!(
            classify_item_update(&a, &b, now, &TimeZone::UTC),
            Change::Neutral
        );
        assert_eq!(
            classify_item_update(&b, &a, now, &TimeZone::UTC),
            Change::Neutral
        );
        // With an allowance it is extra friction.
        a.allowance = Allowance::Daily {
            minutes: 30,
            period: crate::allowance::Period::Day,
        };
        b.allowance = a.allowance.clone();
        assert_eq!(
            classify_item_update(&a, &b, now, &TimeZone::UTC),
            Change::Tighten
        );
        assert_eq!(
            classify_item_update(&b, &a, now, &TimeZone::UTC),
            Change::Loosen
        );
        let mut c = b.clone();
        c.prompt = Some(p(30, 10));
        assert_eq!(
            classify_item_update(&b, &c, now, &TimeZone::UTC),
            Change::Tighten
        );
        assert_eq!(
            classify_item_update(&c, &b, now, &TimeZone::UTC),
            Change::Loosen
        );
        let mut d = c.clone();
        if let Some(p) = d.prompt.as_mut() {
            p.cooldown_secs = 3600;
        }
        assert_eq!(
            classify_item_update(&c, &d, now, &TimeZone::UTC),
            Change::Tighten
        );
        assert_eq!(
            classify_item_update(&d, &c, now, &TimeZone::UTC),
            Change::Loosen
        );
    }

    #[test]
    fn unlimited_allowance_strictness() {
        use crate::allowance::Period;
        let now = Timestamp::UNIX_EPOCH;
        let prompt = crate::item::Prompt {
            wait_secs: 30,
            ask_intent: true,
            max_minutes: 15,
            per_day: 3,
            cooldown_secs: 600,
        };
        let with = |a: Allowance, p: Option<crate::item::Prompt>| {
            let mut i = BlockItem::new(ItemId(1), "a");
            i.web.block.insert(wp("youtube.com"));
            i.allowance = a;
            i.prompt = p;
            i
        };
        let unlimited = with(Allowance::Unlimited, None);
        let unlimited_p = with(Allowance::Unlimited, Some(prompt.clone()));
        let times = [
            Allowance::None,
            Allowance::Daily {
                minutes: 1440,
                period: Period::Day,
            },
            Allowance::Daily {
                minutes: 60,
                period: Period::Week,
            },
            Allowance::Rotate {
                allowed_minutes: 50,
                blocked_minutes: 10,
            },
            Allowance::Rolling {
                minutes: 30,
                hours: 3,
            },
        ];
        for a in times {
            for p in [None, Some(prompt.clone())] {
                let other = with(a.clone(), p.clone());
                // Anything to unlimited is refused while locked.
                assert_eq!(
                    classify_item_update(&other, &unlimited, now, &TimeZone::UTC),
                    Change::Loosen,
                    "{a:?} {p:?} -> unlimited"
                );
                assert_eq!(
                    classify_item_update(&other, &unlimited_p, now, &TimeZone::UTC),
                    Change::Loosen,
                    "{a:?} {p:?} -> unlimited + prompt"
                );
                // Unlimited to a time allowance or none tightens.
                assert_eq!(
                    classify_item_update(&unlimited, &other, now, &TimeZone::UTC),
                    Change::Tighten,
                    "unlimited -> {a:?} {p:?}"
                );
            }
            // Keeping the same prompt (or dropping it for a full block).
            assert_eq!(
                classify_item_update(
                    &unlimited_p,
                    &with(a.clone(), Some(prompt.clone())),
                    now,
                    &TimeZone::UTC
                ),
                Change::Tighten,
                "unlimited + prompt -> {a:?} + prompt"
            );
        }
        assert_eq!(
            classify_item_update(
                &unlimited_p,
                &with(Allowance::None, None),
                now,
                &TimeZone::UTC
            ),
            Change::Tighten
        );
        // A prompt in front of unlimited is stricter than none.
        assert_eq!(
            classify_item_update(&unlimited, &unlimited_p, now, &TimeZone::UTC),
            Change::Tighten
        );
        assert_eq!(
            classify_item_update(&unlimited_p, &unlimited, now, &TimeZone::UTC),
            Change::Loosen
        );
        // A looser prompt loosens, a stricter one tightens.
        let mut looser = unlimited_p.clone();
        if let Some(p) = looser.prompt.as_mut() {
            p.per_day = 0;
        }
        assert_eq!(
            classify_item_update(&unlimited_p, &looser, now, &TimeZone::UTC),
            Change::Loosen
        );
        assert_eq!(
            classify_item_update(&looser, &unlimited_p, now, &TimeZone::UTC),
            Change::Tighten
        );
    }

    #[test]
    fn block_actions() {
        use crate::item::{AppAction, WebAction};
        let now = Timestamp::UNIX_EPOCH;
        let base = BlockItem::new(crate::item::ItemId(1), "x");
        let overlay = BlockItem {
            web_action: WebAction::Overlay,
            ..base.clone()
        };
        assert_eq!(
            classify_item_update(&base, &overlay, now, &TimeZone::UTC),
            Change::Loosen
        );
        assert_eq!(
            classify_item_update(&overlay, &base, now, &TimeZone::UTC),
            Change::Tighten
        );
        let close = BlockItem {
            app_action: AppAction::Close,
            ..base.clone()
        };
        let min = BlockItem {
            app_action: AppAction::Minimize,
            ..base.clone()
        };
        assert_eq!(
            classify_item_update(&base, &close, now, &TimeZone::UTC),
            Change::Tighten
        );
        assert_eq!(
            classify_item_update(&close, &min, now, &TimeZone::UTC),
            Change::Loosen
        );
        assert_eq!(
            classify_item_update(&min, &base, now, &TimeZone::UTC),
            Change::Tighten
        );
        assert_eq!(
            classify_item_update(&base, &min, now, &TimeZone::UTC),
            Change::Loosen
        );
    }

    #[test]
    fn clock_style_is_neutral() {
        let a = Settings::default();
        let b = Settings {
            clock_24h: true,
            ..Settings::default()
        };
        assert_eq!(classify_settings_update(&a, &b), Change::Neutral);
        assert_eq!(classify_settings_update(&b, &a), Change::Neutral);
    }

    #[test]
    fn time_patterns() {
        let t: Timestamp = "2026-12-07T13:05:00Z"
            .parse()
            .unwrap_or(Timestamp::UNIX_EPOCH);
        let z = t.to_zoned(TimeZone::UTC);
        assert_eq!(
            z.strftime(crate::item::time_pattern(false)).to_string(),
            "1:05 PM"
        );
        assert_eq!(
            z.strftime(crate::item::time_pattern(true)).to_string(),
            "13:05"
        );
    }

    #[test]
    fn examples() {
        let mut a = BlockItem::new(ItemId(1), "x");
        a.web.block.insert(wp("reddit.com"));
        let mut b = a.clone();
        b.web.block.insert(wp("x.com"));
        assert_eq!(
            classify_item_update(&a, &b, now(), &TimeZone::UTC),
            Change::Tighten
        );
        assert_eq!(
            classify_item_update(&b, &a, now(), &TimeZone::UTC),
            Change::Loosen
        );
        let mut c = a.clone();
        c.enabled = false;
        assert_eq!(
            classify_item_update(&a, &c, now(), &TimeZone::UTC),
            Change::Loosen
        );
        let mut d = a.clone();
        d.name = "renamed".into();
        assert_eq!(
            classify_item_update(&a, &d, now(), &TimeZone::UTC),
            Change::Neutral
        );
        let mut e = a.clone();
        e.kind = ItemKind::Focus;
        assert_eq!(
            classify_item_update(&a, &e, now(), &TimeZone::UTC),
            Change::Loosen
        );
        let mut f = a.clone();
        f.allowance = Allowance::Daily {
            minutes: 30,
            period: crate::allowance::Period::Day,
        };
        assert_eq!(
            classify_item_update(&a, &f, now(), &TimeZone::UTC),
            Change::Loosen
        );
        assert_eq!(
            classify_item_update(&f, &a, now(), &TimeZone::UTC),
            Change::Tighten
        );
    }

    #[test]
    fn settings() {
        let a = Settings::default();
        let mut b = a.clone();
        b.extension_enforcement = true;
        assert_eq!(classify_settings_update(&a, &b), Change::Tighten);
        assert_eq!(classify_settings_update(&b, &a), Change::Loosen);
        let mut c = a.clone();
        c.friend_is_master = true;
        assert_eq!(classify_settings_update(&a, &c), Change::Loosen);
    }

    #[test]
    fn combined_locks() {
        use crate::lock::LockKind;
        let with = |kinds: Vec<LockKind>, hold: bool| {
            let mut i = BlockItem::new(ItemId(1), "x");
            let mut l = Lock::with_kinds(kinds).unwrap_or_else(|e| unreachable!("{e}"));
            l.hold_while_active = hold;
            i.lock = Some(l);
            i
        };
        let cd = |w| LockKind::Cooldown {
            wait_secs: w,
            relock_secs: 3600,
        };
        let code = |n| LockKind::Code { length: n };
        let one = with(vec![LockKind::Friend], false);
        let two = with(vec![LockKind::Friend, cd(1800)], false);
        let c = |a: &BlockItem, b: &BlockItem| {
            classify_item_update(a, b, now(), &jiff::tz::TimeZone::UTC)
        };
        // Adding a kind tightens, removing one loosens.
        assert_eq!(c(&one, &two), Change::Tighten);
        assert_eq!(c(&two, &one), Change::Loosen);
        // The same kinds in another order: no change.
        assert_eq!(
            c(&two, &with(vec![cd(1800), LockKind::Friend], false)),
            Change::Neutral
        );
        // A kind kept follows its own rules.
        assert_eq!(
            c(&two, &with(vec![LockKind::Friend, cd(3600)], false)),
            Change::Tighten
        );
        assert_eq!(
            c(&two, &with(vec![LockKind::Friend, cd(60)], false)),
            Change::Loosen
        );
        let three = with(vec![LockKind::Friend, cd(1800), code(64)], false);
        assert_eq!(
            c(
                &three,
                &with(vec![code(128), cd(1800), LockKind::Friend], true)
            ),
            Change::Tighten
        );
        assert_eq!(
            c(
                &three,
                &with(vec![code(8), cd(1800), LockKind::Friend], false)
            ),
            Change::Loosen
        );
        // Replacing one kind by another loosens, even with more kinds.
        assert_eq!(
            c(
                &two,
                &with(vec![LockKind::Friend, code(512), LockKind::Restart], false)
            ),
            Change::Loosen
        );
        // No lock at all is the loosest.
        let mut none = one.clone();
        none.lock = None;
        assert_eq!(c(&three, &none), Change::Loosen);
        assert_eq!(c(&none, &three), Change::Tighten);
        // The settings lock works the same way.
        let s = |l: &BlockItem| Settings {
            protection_lock: l.lock.clone(),
            ..Settings::default()
        };
        assert_eq!(
            classify_settings_update(&s(&one), &s(&two)),
            Change::Tighten
        );
        assert_eq!(classify_settings_update(&s(&two), &s(&one)), Change::Loosen);
    }

    // ---- Soundness property: a non-loosening change never unblocks anything.

    const DOMAINS: [&str; 5] = [
        "reddit.com",
        "x.com",
        "youtube.com",
        "youtube.com/shorts",
        "news.ycombinator.com",
    ];
    const URLS: [&str; 6] = [
        "https://reddit.com/r/rust",
        "https://old.reddit.com/",
        "https://x.com/home",
        "https://www.youtube.com/shorts/1",
        "https://www.youtube.com/watch?v=1",
        "https://news.ycombinator.com/",
    ];
    const KEYWORDS: [&str; 2] = ["shorts", "rust"];
    const APPS: [&str; 3] = ["exe:steam", "exe:discord", "flatpak:org.telegram.desktop"];

    fn subset<T: Clone + Ord>(pool: &[T], mask: u8) -> BTreeSet<T> {
        pool.iter()
            .enumerate()
            .filter(|(i, _)| mask & (1 << i) != 0)
            .map(|(_, v)| v.clone())
            .collect()
    }

    fn arb_item() -> impl Strategy<Value = BlockItem> {
        (
            any::<u8>(),
            any::<u8>(),
            any::<u8>(),
            any::<u8>(),
            any::<bool>(),
            any::<bool>(),
            0u8..4,
            0u8..4,
            any::<bool>(),
            any::<bool>(),
        )
            .prop_map(
                |(block, allow, kw, apps, enabled, focus, sched, allowance, ends, prompt)| {
                    let pats: Vec<WebPattern> = DOMAINS.iter().map(|d| wp(d)).collect();
                    let apps_pool: Vec<AppPattern> = APPS
                        .iter()
                        .filter_map(|a| AppPattern::parse(a).ok())
                        .collect();
                    let kws: Vec<String> = KEYWORDS.iter().map(|s| (*s).to_owned()).collect();
                    let mut i = BlockItem::new(ItemId(1), "p");
                    i.kind = if focus {
                        ItemKind::Focus
                    } else {
                        ItemKind::Blocker
                    };
                    i.enabled = enabled;
                    i.web.block = subset(&pats, block);
                    i.web.allow = subset(&pats, allow);
                    i.web.keywords = subset(&kws, kw);
                    i.apps = subset(&apps_pool, apps);
                    let r = |s: &str| s.parse::<TimeRange>().unwrap_or(TimeRange::WHOLE_DAY);
                    i.schedule = match sched {
                        0 => Schedule::Always,
                        1 => Schedule::Weekly(WeekSchedule::on_days(
                            &[0, 1, 2, 3, 4],
                            &[r("09:00-17:00")],
                        )),
                        2 => Schedule::Weekly(WeekSchedule::on_days(&[0], &[r("22:00-07:00")])),
                        _ => Schedule::Weekly(WeekSchedule::on_days(&[0, 1], &[r("08:00-18:00")])),
                    };
                    i.allowance = match allowance {
                        0 => Allowance::None,
                        1 => Allowance::Daily {
                            minutes: 5,
                            period: crate::allowance::Period::Day,
                        },
                        2 => Allowance::Daily {
                            minutes: 30,
                            period: crate::allowance::Period::Day,
                        },
                        _ => Allowance::Unlimited,
                    };
                    if prompt {
                        i.prompt = Some(crate::item::Prompt {
                            wait_secs: 30,
                            ask_intent: true,
                            max_minutes: 15,
                            per_day: 3,
                            cooldown_secs: 0,
                        });
                    }
                    if ends {
                        i.ends_at = now().checked_add(jiff::SignedDuration::from_hours(48)).ok();
                    }
                    i
                },
            )
    }

    fn blocked_set(item: &BlockItem, used_secs: u64) -> BTreeSet<(usize, usize)> {
        let mut out = BTreeSet::new();
        let mut state = State::default();
        state.items.push(item.clone());
        let lib = PresetLibrary::new();
        // Sample instants across a week starting Monday 2026-12-07.
        for (ti, hour) in [0i64, 9, 12, 23, 33, 60, 150].iter().enumerate() {
            let base: jiff::civil::DateTime = "2026-12-07T00:00".parse().unwrap_or_default();
            let z: Zoned = base
                .to_zoned(TimeZone::UTC)
                .and_then(|z| z.checked_add(jiff::SignedDuration::from_hours(*hour)))
                .unwrap_or_else(|_| Zoned::now());
            let mut usage = UsageLedger::default();
            usage.record(item.id, &item.allowance, used_secs, &z);
            let eval = evaluate(&state, &usage, &z);
            for (ui, u) in URLS.iter().enumerate() {
                let p = Page::parse(u, Some("Rust shorts")).unwrap_or_else(|| unreachable!());
                if matches!(
                    page_verdict(&state, &eval, &lib, &p),
                    PageVerdict::Block { .. }
                ) {
                    out.insert((ti, ui));
                }
            }
            for (_, rule) in crate::engine::blocking_app_rules(&state, &eval) {
                out.insert((
                    ti,
                    100 + APPS
                        .iter()
                        .position(|a| *a == rule.to_string())
                        .unwrap_or(99),
                ));
            }
        }
        out
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(400))]
        #[test]
        fn tightening_never_unblocks(old in arb_item(), new in arb_item(), used in prop_oneof![Just(0u64), Just(400u64), Just(4000u64)]) {
            let c = classify_item_update(&old, &new, now(), &TimeZone::UTC);
            if c != Change::Loosen {
                let before = blocked_set(&old, used);
                let after = blocked_set(&new, used);
                prop_assert!(before.is_subset(&after), "classified {:?} but unblocked {:?}", c, before.difference(&after).collect::<Vec<_>>());
            }
        }
    }

    // ---- Calendar dates on a weekly schedule.

    /// Monday 2026-12-07 10:00 UTC.
    fn dates_now() -> Zoned {
        jiff::civil::date(2026, 12, 7)
            .at(10, 0, 0, 0)
            .to_zoned(TimeZone::UTC)
            .unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn with_dates(routine: &[usize], ranges: &[&str], dates: &[(i64, &[&str])]) -> BlockItem {
        let r = |s: &str| s.parse::<TimeRange>().unwrap_or(TimeRange::WHOLE_DAY);
        let rs: Vec<TimeRange> = ranges.iter().map(|s| r(s)).collect();
        let mut w = WeekSchedule::on_days(routine, &rs);
        let first = dates_now().date();
        for (off, rs) in dates {
            let d = first
                .checked_add(jiff::Span::new().days(*off))
                .unwrap_or(first);
            w.dates.insert(d, rs.iter().map(|s| r(s)).collect());
        }
        let mut i = BlockItem::new(ItemId(1), "dates");
        i.web.block.insert(wp("reddit.com"));
        i.schedule = Schedule::Weekly(w);
        i
    }

    #[test]
    fn dates_while_locked() {
        let now = dates_now();
        let (ts, tz) = (now.timestamp(), now.time_zone());
        let base = with_dates(&[0, 1, 2, 3, 4], &["09:00-17:00"], &[]);
        // A day off (Friday the 11th) is a loosening, so a locked rule
        // refuses it; taking it back is a tightening.
        let off = with_dates(&[0, 1, 2, 3, 4], &["09:00-17:00"], &[(4, &[])]);
        assert_eq!(classify_item_update(&base, &off, ts, tz), Change::Loosen);
        assert_eq!(classify_item_update(&off, &base, ts, tz), Change::Tighten);
        // Extra slots on a date tighten; removing slots from it loosens.
        let extra = with_dates(&[0, 1, 2, 3, 4], &["09:00-17:00"], &[(5, &["10:00-12:00"])]);
        assert_eq!(classify_item_update(&base, &extra, ts, tz), Change::Tighten);
        assert_eq!(classify_item_update(&extra, &base, ts, tz), Change::Loosen);
        // A day off in the past changes nothing that matters.
        let past = with_dates(&[0, 1, 2, 3, 4], &["09:00-17:00"], &[(-3, &[])]);
        assert_eq!(classify_item_update(&base, &past, ts, tz), Change::Tighten);
        // The lock that opens outside the schedule opens on a day off, and
        // `hold_while_active` doesn't hold it there.
        let mut locked = off.clone();
        locked.lock = Some(
            crate::lock::Lock::new(crate::lock::LockKind::OutsideSchedule)
                .unwrap_or_else(|e| unreachable!("{e}")),
        );
        let day = |d: i8, h: i8| {
            jiff::civil::date(2026, 12, d)
                .at(h, 0, 0, 0)
                .to_zoned(TimeZone::UTC)
                .unwrap_or_else(|e| unreachable!("{e}"))
                .timestamp()
        };
        // Thursday the 10th: closed during the routine, open before it.
        assert!(!locked.is_locked(day(10, 8), tz));
        assert!(locked.is_locked(day(10, 10), tz));
        // Friday the 11th is a day off: open all day.
        assert!(!locked.is_locked(day(11, 10), tz));
        let mut held = off;
        held.lock = Some({
            let mut l = crate::lock::Lock::new(crate::lock::LockKind::Restart)
                .unwrap_or_else(|e| unreachable!("{e}"));
            l.hold_while_active = true;
            l
        });
        assert_eq!(
            held.lock_needs(day(10, 10), tz),
            Some(crate::lock::LockNeeds::OutsideSchedule)
        );
        assert_eq!(
            held.lock_needs(day(11, 10), tz),
            held.lock.as_ref().map(|l| l.needs(day(11, 10)))
        );
    }

    const DATE_RANGES: [&[&str]; 5] = [
        &[],
        &["09:00-17:00"],
        &["22:00-02:00"],
        &["00:00-24:00"],
        &["12:00-13:00", "19:00-23:00"],
    ];

    fn arb_dated_item() -> impl Strategy<Value = BlockItem> {
        (
            0u8..4,
            prop::collection::vec((-2i64..18, 0usize..DATE_RANGES.len()), 0..5),
            any::<bool>(),
            0u8..3,
        )
            .prop_map(|(routine, dates, enabled, allowance)| {
                let dates: Vec<(i64, &[&str])> = dates
                    .into_iter()
                    .map(|(o, i)| (o, DATE_RANGES[i]))
                    .collect();
                let mut i = match routine {
                    0 => with_dates(&[], &[], &dates),
                    1 => with_dates(&[0, 1, 2, 3, 4], &["09:00-17:00"], &dates),
                    2 => with_dates(&[4, 5], &["22:00-02:00"], &dates),
                    _ => {
                        let mut i = with_dates(&[], &[], &dates);
                        if dates.is_empty() {
                            i.schedule = Schedule::Always;
                        }
                        i
                    }
                };
                i.enabled = enabled;
                i.allowance = match allowance {
                    0 => Allowance::None,
                    1 => Allowance::Daily {
                        minutes: 5,
                        period: crate::allowance::Period::Day,
                    },
                    _ => Allowance::Unlimited,
                };
                i
            })
    }

    /// Instants from `dates_now()` on, every 20 minutes for three weeks,
    /// at which `item` blocks reddit.
    fn blocked_instants(item: &BlockItem, used_secs: u64) -> BTreeSet<i64> {
        let mut state = State::default();
        state.items.push(item.clone());
        let lib = PresetLibrary::new();
        let page = Page::parse("https://reddit.com/", None).unwrap_or_else(|| unreachable!());
        (0..(3 * 7 * 72))
            .filter(|step| {
                let z = dates_now()
                    .checked_add(jiff::SignedDuration::from_mins(step * 20))
                    .unwrap_or_else(|e| unreachable!("{e}"));
                let mut usage = UsageLedger::default();
                usage.record(item.id, &item.allowance, used_secs, &z);
                let eval = evaluate(&state, &usage, &z);
                matches!(
                    page_verdict(&state, &eval, &lib, &page),
                    PageVerdict::Block { .. }
                )
            })
            .collect()
    }

    // ---- Allowances limited to some times (`allowance_during`).

    fn during(days: &[usize], ranges: &[&str], dates: &[(i64, &[&str])]) -> WeekSchedule {
        let Schedule::Weekly(w) = with_dates(days, ranges, dates).schedule else {
            unreachable!()
        };
        w
    }

    #[test]
    fn allowance_during_strictness() {
        let now = dates_now();
        let (ts, tz) = (now.timestamp(), now.time_zone());
        let mut base = with_dates(&[0, 1, 2, 3, 4], &["09:00-12:00", "13:00-17:00"], &[]);
        base.allowance = Allowance::Daily {
            minutes: 20,
            period: crate::allowance::Period::Day,
        };
        let with = |w: Option<WeekSchedule>| {
            let mut i = base.clone();
            i.allowance_during = w;
            i
        };
        let all = with(None);
        let afternoons = with(Some(during(&[0, 1, 2, 3, 4], &["13:00-17:00"], &[])));
        let late = with(Some(during(&[0, 1, 2, 3, 4], &["15:00-17:00"], &[])));
        let mon_only = with(Some(during(&[0], &["13:00-17:00"], &[])));
        // Limiting the allowance to some times tightens; back to all times
        // loosens.
        assert_eq!(
            classify_item_update(&all, &afternoons, ts, tz),
            Change::Tighten
        );
        assert_eq!(
            classify_item_update(&afternoons, &all, ts, tz),
            Change::Loosen
        );
        // Fewer times tighten, more loosen.
        assert_eq!(
            classify_item_update(&afternoons, &late, ts, tz),
            Change::Tighten
        );
        assert_eq!(
            classify_item_update(&late, &afternoons, ts, tz),
            Change::Loosen
        );
        assert_eq!(
            classify_item_update(&afternoons, &mon_only, ts, tz),
            Change::Tighten
        );
        assert_eq!(
            classify_item_update(&afternoons, &afternoons.clone(), ts, tz),
            Change::Neutral
        );
        // Dates the other way round from a schedule: a day off from the
        // allowance (blocked all that day) tightens; extra allowed time on
        // a date loosens.
        let off = with(Some(during(
            &[0, 1, 2, 3, 4],
            &["13:00-17:00"],
            &[(3, &[])],
        )));
        assert_eq!(
            classify_item_update(&afternoons, &off, ts, tz),
            Change::Tighten
        );
        assert_eq!(
            classify_item_update(&off, &afternoons, ts, tz),
            Change::Loosen
        );
        let extra = with(Some(during(
            &[0, 1, 2, 3, 4],
            &["13:00-17:00"],
            &[(5, &["10:00-12:00"])],
        )));
        assert_eq!(
            classify_item_update(&afternoons, &extra, ts, tz),
            Change::Loosen
        );
        // Combined with the allowance: both must not loosen.
        let mut more_minutes = late.clone();
        more_minutes.allowance = Allowance::Daily {
            minutes: 30,
            period: crate::allowance::Period::Day,
        };
        assert_eq!(
            classify_item_update(&afternoons, &more_minutes, ts, tz),
            Change::Loosen
        );
        let mut fewer_minutes = late.clone();
        fewer_minutes.allowance = Allowance::Daily {
            minutes: 10,
            period: crate::allowance::Period::Day,
        };
        assert_eq!(
            classify_item_update(&afternoons, &fewer_minutes, ts, tz),
            Change::Tighten
        );
        // Unlimited all the time to unlimited in the afternoons tightens.
        let mut u_all = all.clone();
        u_all.allowance = Allowance::Unlimited;
        let mut u_aft = afternoons.clone();
        u_aft.allowance = Allowance::Unlimited;
        assert_eq!(
            classify_item_update(&u_all, &u_aft, ts, tz),
            Change::Tighten
        );
        assert_eq!(classify_item_update(&u_aft, &u_all, ts, tz), Change::Loosen);
        // Dropping the allowance altogether tightens, whatever its times.
        let mut none = base.clone();
        none.allowance = Allowance::None;
        assert_eq!(
            classify_item_update(&afternoons, &none, ts, tz),
            Change::Tighten
        );
    }

    const DURING: [&[&str]; 4] = [
        &["13:00-17:00"],
        &["09:00-12:00"],
        &["22:00-02:00"],
        &["00:00-24:00"],
    ];

    fn arb_during_item() -> impl Strategy<Value = BlockItem> {
        (
            0u8..3,
            0u8..5,
            any::<bool>(),
            prop::option::of((
                prop::sample::subsequence(vec![0usize, 1, 2, 3, 4, 5, 6], 1..=7),
                0usize..DURING.len(),
                prop::collection::vec((-2i64..18, 0usize..DATE_RANGES.len()), 0..3),
            )),
        )
            .prop_map(|(sched, allowance, prompt, w)| {
                let mut i = match sched {
                    0 => with_dates(&[0, 1, 2, 3, 4], &["09:00-12:00", "13:00-17:00"], &[]),
                    1 => with_dates(&[0, 1, 2, 3, 4], &["09:00-17:00"], &[]),
                    _ => {
                        let mut i = with_dates(&[], &[], &[]);
                        i.schedule = Schedule::Always;
                        i
                    }
                };
                i.allowance = match allowance {
                    0 => Allowance::None,
                    1 => Allowance::Daily {
                        minutes: 5,
                        period: crate::allowance::Period::Day,
                    },
                    2 => Allowance::Daily {
                        minutes: 30,
                        period: crate::allowance::Period::Day,
                    },
                    3 => Allowance::Rotate {
                        allowed_minutes: 10,
                        blocked_minutes: 50,
                    },
                    _ => Allowance::Unlimited,
                };
                if prompt {
                    i.prompt = Some(crate::item::Prompt {
                        wait_secs: 30,
                        ask_intent: true,
                        max_minutes: 15,
                        per_day: 3,
                        cooldown_secs: 0,
                    });
                }
                i.allowance_during = w.map(|(days, ri, dates)| {
                    let dates: Vec<(i64, &[&str])> = dates
                        .into_iter()
                        .map(|(o, d)| (o, DATE_RANGES[d]))
                        .collect();
                    during(&days, DURING[ri], &dates)
                });
                i
            })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(400))]
        /// Narrowing the times an allowance applies (together with any
        /// other change classed as not loosening) never unblocks reddit at
        /// an instant over the next three weeks. `mix` makes most cases
        /// change little, so that many of them are not loosenings.
        #[test]
        fn tightening_allowance_during_never_unblocks(old in arb_during_item(), other in arb_during_item(), mix in 0u8..4, edit in 0u8..6, days in any::<u8>(), off in -1i64..10, used in prop_oneof![Just(0u64), Just(400u64), Just(4000u64)]) {
            let mut new = old.clone();
            // The new times: the old ones with a few days or a date taken
            // away or added, none (all times), or unrelated ones.
            let whole = || vec![TimeRange::WHOLE_DAY];
            let date = dates_now().date().checked_add(jiff::Span::new().days(off)).unwrap_or(dates_now().date());
            new.allowance_during = match (old.allowance_during.clone(), edit) {
                (_, 4) => None,
                (Some(mut w), 0..=3) => {
                    for d in (0..7).filter(|d| days & (1 << d) != 0) {
                        match edit {
                            0 => w.day_mut(d).clear(),
                            1 => *w.day_mut(d) = whole(),
                            _ => {}
                        }
                    }
                    match edit {
                        2 => { w.dates.insert(date, Vec::new()); }
                        3 => { w.dates.insert(date, whole()); }
                        _ => {}
                    }
                    Some(w)
                }
                _ => other.allowance_during.clone(),
            };
            match mix {
                0 => new = other,
                1 => new.allowance = other.allowance,
                2 => new.prompt = other.prompt,
                _ => {}
            }
            let now = dates_now();
            let c = classify_item_update(&old, &new, now.timestamp(), now.time_zone());
            if c != Change::Loosen {
                let before = blocked_instants(&old, used);
                let after = blocked_instants(&new, used);
                prop_assert!(before.is_subset(&after), "classified {:?} but unblocked at {:?}", c, before.difference(&after).take(3).collect::<Vec<_>>());
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(300))]
        #[test]
        fn tightening_dates_never_unblocks(old in arb_dated_item(), new in arb_dated_item(), used in prop_oneof![Just(0u64), Just(4000u64)]) {
            let now = dates_now();
            let c = classify_item_update(&old, &new, now.timestamp(), now.time_zone());
            if c != Change::Loosen {
                let before = blocked_instants(&old, used);
                let after = blocked_instants(&new, used);
                prop_assert!(before.is_subset(&after), "classified {:?} but unblocked at {:?}", c, before.difference(&after).take(3).collect::<Vec<_>>());
            }
        }
    }

    // ---- Re-entry waits and turning back on.

    fn reentry(wait: u32, add: u32, reset: crate::item::ReentryReset) -> crate::item::Reentry {
        crate::item::Reentry {
            wait_secs: wait,
            add_secs: add,
            reset,
        }
    }

    #[test]
    fn reentry_and_reenable_strictness() {
        use crate::item::{Reenable, ReentryReset as Rs};
        let (ts, tz) = (now(), TimeZone::UTC);
        let mut base = BlockItem::new(ItemId(1), "a");
        base.web.block.insert(wp("youtube.com"));
        base.allowance = Allowance::Unlimited;
        let with = |r: Option<crate::item::Reentry>| {
            let mut i = base.clone();
            i.reentry = r;
            i
        };
        let c = |a: &BlockItem, b: &BlockItem| classify_item_update(a, b, ts, &tz);
        let none = with(None);
        let mid = with(Some(reentry(1800, 600, Rs::Slots)));
        assert_eq!(c(&none, &mid), Change::Tighten);
        assert_eq!(c(&mid, &none), Change::Loosen);
        assert_eq!(c(&mid, &mid.clone()), Change::Neutral);
        for (tighter, looser) in [
            (reentry(3600, 600, Rs::Slots), reentry(60, 600, Rs::Slots)),
            (reentry(1800, 900, Rs::Slots), reentry(1800, 0, Rs::Slots)),
            (reentry(1800, 600, Rs::Day), reentry(1800, 300, Rs::Slots)),
        ] {
            assert_eq!(
                c(&mid, &with(Some(tighter))),
                Change::Tighten,
                "{tighter:?}"
            );
            assert_eq!(c(&mid, &with(Some(looser))), Change::Loosen, "{looser:?}");
        }
        // Per day back to per time slot loosens.
        let day = with(Some(reentry(1800, 600, Rs::Day)));
        assert_eq!(c(&day, &mid), Change::Loosen);
        assert_eq!(c(&mid, &day), Change::Tighten);
        // Mixed: longer wait but smaller increment.
        assert_eq!(
            c(&mid, &with(Some(reentry(7200, 0, Rs::Day)))),
            Change::Loosen
        );
        // Dropping the allowance altogether (and with it the wait)
        // tightens.
        let mut flat = none.clone();
        flat.allowance = Allowance::None;
        assert_eq!(c(&mid, &flat), Change::Tighten);

        let re = |days: Vec<u8>, times: Vec<u16>| {
            let mut i = base.clone();
            i.reenable = Some(Reenable { days, times });
            i
        };
        let daily = re((0..7).collect(), vec![0]);
        assert_eq!(c(&none, &daily), Change::Tighten);
        assert_eq!(c(&daily, &none), Change::Loosen);
        assert_eq!(
            c(&daily, &re((0..7).collect(), vec![0, 780])),
            Change::Tighten
        );
        assert_eq!(c(&daily, &re(vec![0, 2], vec![0])), Change::Loosen);
        assert_eq!(c(&daily, &re((0..7).collect(), vec![60])), Change::Loosen);
        // The same in another order is no change.
        assert_eq!(
            c(&re(vec![2, 0], vec![780, 0]), &re(vec![0, 2], vec![0, 780])),
            Change::Neutral
        );
    }

    fn arb_reentry_item() -> impl Strategy<Value = BlockItem> {
        use crate::item::ReentryReset as Rs;
        (
            0u8..3,
            0u8..4,
            any::<bool>(),
            prop::option::of((
                prop::sample::select(vec![60u32, 600, 1800, 3600]),
                prop::sample::select(vec![0u32, 300, 1800]),
                any::<bool>(),
            )),
        )
            .prop_map(|(sched, allowance, prompt, r)| {
                let mut i = match sched {
                    0 => with_dates(&[0, 1, 2, 3, 4], &["09:00-12:00", "13:00-17:00"], &[]),
                    1 => with_dates(&[0, 1, 2, 3, 4, 5, 6], &["22:00-02:00"], &[]),
                    _ => {
                        let mut i = with_dates(&[], &[], &[]);
                        i.schedule = Schedule::Always;
                        i
                    }
                };
                i.allowance = match allowance {
                    0 => Allowance::None,
                    1 => Allowance::Daily {
                        minutes: 30,
                        period: crate::allowance::Period::Day,
                    },
                    2 => Allowance::Rotate {
                        allowed_minutes: 10,
                        blocked_minutes: 20,
                    },
                    _ => Allowance::Unlimited,
                };
                if prompt {
                    i.prompt = Some(crate::item::Prompt {
                        wait_secs: 0,
                        ask_intent: false,
                        max_minutes: 15,
                        per_day: 0,
                        cooldown_secs: 0,
                    });
                }
                if i.allowance != Allowance::None {
                    i.reentry =
                        r.map(|(w, a, day)| reentry(w, a, if day { Rs::Day } else { Rs::Slots }));
                }
                i
            })
    }

    /// Instants every 5 minutes over two days from `dates_now()` at which
    /// `item` blocks reddit, with the entries in `ledger`.
    fn blocked_with(item: &BlockItem, ledger: &UsageLedger) -> BTreeSet<i64> {
        let mut state = State::default();
        state.items.push(item.clone());
        let lib = PresetLibrary::new();
        let page = Page::parse("https://reddit.com/", None).unwrap_or_else(|| unreachable!());
        (0..(2 * 288))
            .filter(|step| {
                let z = dates_now()
                    .checked_add(jiff::SignedDuration::from_mins(step * 5))
                    .unwrap_or_else(|e| unreachable!("{e}"));
                let eval = evaluate(&state, ledger, &z);
                matches!(
                    page_verdict(&state, &eval, &lib, &page),
                    PageVerdict::Block { .. }
                )
            })
            .collect()
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(300))]
        /// A change classed as not loosening never unblocks reddit at any
        /// sampled instant, over sampled traces of entries (ends of
        /// stretches, sessions or phases, and a stretch still open).
        #[test]
        fn tightening_reentry_never_unblocks(
            old in arb_reentry_item(),
            other in arb_reentry_item(),
            edit in 0u8..6,
            ends in prop::collection::vec(0i64..(2 * 24 * 60), 0..8),
            open in prop::option::of(0i64..(2 * 24 * 60)),
        ) {
            use crate::item::ReentryReset as Rs;
            let mut new = old.clone();
            match edit {
                0 => new = other,
                1 => new.reentry = new.reentry.map(|r| reentry(r.wait_secs * 2, r.add_secs, r.reset)),
                2 => new.reentry = new.reentry.map(|r| reentry(r.wait_secs, r.add_secs + 600, Rs::Day)),
                3 => new.reentry = new.reentry.map(|r| reentry(r.wait_secs / 2 + 1, r.add_secs, r.reset)),
                4 => new.reentry = other.reentry,
                _ => {
                    new.allowance = other.allowance;
                    new.reentry = if new.allowance == Allowance::None { None } else { old.reentry };
                }
            }
            let at = |m: i64| dates_now().timestamp().checked_add(jiff::SignedDuration::from_mins(m)).unwrap_or(Timestamp::UNIX_EPOCH);
            let mut ledger = UsageLedger::default();
            let mut st = crate::allowance::ReentryState {
                ends: ends.iter().map(|m| at(*m)).collect(),
                ..Default::default()
            };
            st.ends.sort_unstable();
            st.open = open.map(|m| (at(m), at(m)));
            ledger.reentry.insert(ItemId(1), st);
            let c = classify_item_update(&old, &new, dates_now().timestamp(), dates_now().time_zone());
            if c != Change::Loosen && new.validate().is_ok() {
                let before = blocked_with(&old, &ledger);
                let after = blocked_with(&new, &ledger);
                prop_assert!(before.is_subset(&after), "classified {:?} but unblocked at {:?}", c, before.difference(&after).take(3).collect::<Vec<_>>());
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(300))]
        /// Folding a gentle prompt's cooldown into the re-entry wait never
        /// lets anyone in sooner than the old "longer of the two" rule,
        /// over sampled session histories (finished sessions, one still
        /// open, ends already counted as entries or not yet). A client
        /// re-sending the old cooldown changes nothing.
        #[test]
        fn folding_the_prompt_cooldown_never_unblocks(
            base in arb_reentry_item(),
            cooldown in prop::sample::select(vec![60u32, 600, 1800, 3600, 4 * 3600, 86400]),
            per_day in 0u32..3,
            sessions in prop::collection::vec((0i64..(36 * 60), 1i64..90), 0..6),
            open in prop::option::of(1i64..90),
            seen_all in any::<bool>(),
        ) {
            let mut old = base;
            old.prompt = Some(crate::item::Prompt {
                wait_secs: 0,
                ask_intent: false,
                max_minutes: 90,
                per_day,
                cooldown_secs: cooldown,
            });
            let mut folded = old.clone();
            prop_assert!(folded.fold_prompt_cooldown());
            prop_assert_eq!(folded.prompt.as_ref().map(|p| p.cooldown_secs), Some(0));
            prop_assert!(!folded.clone().fold_prompt_cooldown(), "folding twice changes nothing");
            if old.validate().is_ok() {
                prop_assert!(folded.validate().is_ok(), "{:?}", folded.validate());
            }
            // Re-sending the old item (folded on arrival) is no change.
            let mut resent = old.clone();
            resent.fold_prompt_cooldown();
            let ts = dates_now().timestamp();
            prop_assert_eq!(classify_item_update(&folded, &resent, ts, dates_now().time_zone()), Change::Neutral);

            // Sessions before now (minutes ago, length), oldest first.
            let at = |m: i64| ts.checked_add(jiff::SignedDuration::from_mins(m)).unwrap_or(Timestamp::UNIX_EPOCH);
            let mut spans: Vec<(Timestamp, Timestamp)> = sessions
                .iter()
                .map(|(ago, len)| (at(-ago - len), at(-ago)))
                .collect();
            spans.sort_unstable();
            let mut ledger = UsageLedger::default();
            let today = dates_now().date();
            let midnight = dates_now().start_of_day().map_or(ts, |z| z.timestamp());
            let mut started_today = u32::try_from(spans.iter().filter(|(s, _)| *s >= midnight).count()).unwrap_or(0);
            let mut ends: Vec<Timestamp> = spans.iter().map(|(_, e)| *e).collect();
            ends.sort_unstable();
            if let Some(last) = ends.last() {
                ledger.last_session_end.insert(ItemId(1), *last);
            }
            if let Some(len) = open {
                ledger.sessions.insert(ItemId(1), crate::allowance::Session {
                    started: at(-1),
                    until: at(len),
                    intent: String::new(),
                });
                started_today += 1;
            }
            ledger.sessions_today.insert(ItemId(1), (today, started_today));
            // An item that already had a wait has its session ends counted
            // as entries (the last perhaps not yet); one without has none.
            if old.reentry.is_some() && !ends.is_empty() {
                let counted = if seen_all { ends.len() } else { ends.len() - 1 };
                ledger.reentry.insert(ItemId(1), crate::allowance::ReentryState {
                    ends: ends[..counted].to_vec(),
                    open: None,
                    session_seen: counted.checked_sub(1).map(|k| ends[k]),
                });
            }
            let before = blocked_with(&old, &ledger);
            let after = blocked_with(&folded, &ledger);
            prop_assert!(before.is_subset(&after), "folded but unblocked at {:?}", before.difference(&after).take(3).collect::<Vec<_>>());
            // Behind a prompt a page is blocked either way: compare how
            // strict the status is (a full block, the prompt, or in).
            let strictness = |s: &ItemStatus| match s {
                ItemStatus::Blocking { .. } => 2,
                ItemStatus::Gated { .. } => 1,
                _ => 0,
            };
            for step in 0..(2 * 288) {
                let z = dates_now()
                    .checked_add(jiff::SignedDuration::from_mins(step * 5))
                    .unwrap_or_else(|e| unreachable!("{e}"));
                let (a, b) = (item_status(&old, &ledger, &z), item_status(&folded, &ledger, &z));
                prop_assert!(strictness(&b) >= strictness(&a), "at step {}: {:?} folded, {:?} before", step, b, a);
            }
        }
    }
}
