//! "Where": items that depend on which network the computer is on.
//!
//! An item's [`Places`] say where it is in force:
//!
//! - `anywhere` (the default): everywhere, as before;
//! - `only`: only while the computer is on one of the listed networks;
//! - `except`: everywhere except on the listed networks.
//!
//! Places come on top of the schedule and allowance (both must agree for
//! the item to be in force). Networks are referenced by an opaque
//! [`NetworkId`]; what identifies a network (SSID, access points, gateway)
//! lives only in the daemon's encrypted network store.
//!
//! ## Unknown networks
//!
//! The daemon describes where the computer is as a [`Here`]: the saved
//! networks it positively recognised, and whether *every* active
//! connection was identified (`confirmed`). Disconnected, detection
//! failures and an unrecognised access point of a saved Wi-Fi name all
//! count as not confirmed. The rule ([`place_verdict`]):
//!
//! - `except`: in force unless a listed network is positively recognised.
//!   Unknown never turns it off.
//! - `only`: in force while a listed network is recognised. When nothing
//!   listed is recognised and the situation is confirmed (on some other,
//!   identified network), it is not in force. When it is *not* confirmed
//!   (disconnected, detection failed), it is not in force either, except
//!   while the item's lock is closed and the last confirmed situation was
//!   on a listed network: then it stays in force until a different network
//!   is confirmed. Turning Wi-Fi off is no escape.
//! - An item that needs its networks picked again (after a backup restored
//!   without its password) is in force everywhere.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::PolicyError;
use crate::allowance::UsageLedger;
use crate::authz::Change;
use crate::engine::{Evaluation, ItemStatus, evaluate};
use crate::item::State;

/// Most networks one item may list.
pub const MAX_ITEM_NETWORKS: usize = 32;

/// A saved network, by an opaque id (`net-` and 16 hex digits).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct NetworkId(pub String);

impl NetworkId {
    pub fn is_valid(&self) -> bool {
        !self.0.is_empty()
            && self.0.len() <= 64
            && self
                .0
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    }
}

impl std::fmt::Display for NetworkId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaceMode {
    /// In force everywhere (the strictest).
    #[default]
    Anywhere,
    /// In force only on the listed networks.
    Only,
    /// In force everywhere except on the listed networks.
    Except,
}

/// Where an item is in force.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Places {
    #[serde(default)]
    pub mode: PlaceMode,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub networks: BTreeSet<NetworkId>,
    /// The networks were lost (a backup restored without its password, or
    /// a network forgotten): until some are picked again the item is in
    /// force everywhere. Set by the daemon; cleared once `networks` is
    /// not empty.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_networks: bool,
    /// `only` items, hardcore: going offline (Wi-Fi off, cable out,
    /// detection failing) doesn't take the item out of force; it holds on
    /// to the last confirmed network until a different one is confirmed.
    /// Off by default: then being on no known network means not in force.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hold_offline: bool,
}

/// What the places amount to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effective<'a> {
    Anywhere,
    Only(&'a BTreeSet<NetworkId>),
    Except(&'a BTreeSet<NetworkId>),
}

impl Places {
    /// Today's behaviour: in force everywhere, nothing to store.
    pub fn is_anywhere(&self) -> bool {
        self.mode == PlaceMode::Anywhere && self.networks.is_empty() && !self.needs_networks
    }

    pub fn effective(&self) -> Effective<'_> {
        if self.needs_networks || self.networks.is_empty() {
            return Effective::Anywhere;
        }
        match self.mode {
            PlaceMode::Anywhere => Effective::Anywhere,
            PlaceMode::Only => Effective::Only(&self.networks),
            PlaceMode::Except => Effective::Except(&self.networks),
        }
    }

    /// Tidy what a client sent: `anywhere` lists nothing, and picking
    /// networks again ends `needs_networks`.
    pub fn normalize(&mut self) {
        if self.mode == PlaceMode::Anywhere {
            self.networks.clear();
            self.needs_networks = false;
        } else if !self.networks.is_empty() {
            self.needs_networks = false;
        }
        if self.mode != PlaceMode::Only {
            self.hold_offline = false;
        }
    }

    pub fn validate(&self) -> Result<(), PolicyError> {
        if self.mode != PlaceMode::Anywhere && self.networks.is_empty() && !self.needs_networks {
            return Err(PolicyError::Item(
                "pick at least one network for “only on” or “except on”".into(),
            ));
        }
        if self.networks.len() > MAX_ITEM_NETWORKS {
            return Err(PolicyError::Item(format!(
                "at most {MAX_ITEM_NETWORKS} networks per rule"
            )));
        }
        if let Some(n) = self.networks.iter().find(|n| !n.is_valid()) {
            return Err(PolicyError::Item(format!("invalid network id {:?}", n.0)));
        }
        Ok(())
    }

    /// The same places without `id` (a forgotten network). Losing the
    /// last network makes the item need networks again (in force
    /// everywhere), never "nowhere".
    #[must_use]
    pub fn without(&self, id: &NetworkId) -> Self {
        let mut p = self.clone();
        if p.networks.remove(id) && p.networks.is_empty() && p.mode != PlaceMode::Anywhere {
            p.needs_networks = true;
        }
        p
    }
}

/// Where the computer is, as far as the daemon can tell.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Here {
    /// Saved networks positively recognised right now.
    pub matched: BTreeSet<NetworkId>,
    /// Every active connection was identified (there is at least one, and
    /// detection worked). False when disconnected or unsure.
    pub confirmed: bool,
    /// `matched` at the last confirmed moment (kept across restarts).
    pub last_confirmed: Option<BTreeSet<NetworkId>>,
}

/// Why an item is (or is not) in force where the computer is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaceReason {
    /// No places: in force everywhere.
    Anywhere,
    /// Its networks must be picked again; in force everywhere meanwhile.
    NeedsNetworks,
    /// `only`: on a listed network.
    OnListed,
    /// `only`: on another, identified network.
    NotOnListed,
    /// `only`, hardcore (`hold_offline`): the network is unknown
    /// (disconnected, or detection failed) and the last confirmed one was
    /// listed; held.
    HeldLastNetwork,
    /// `only`: the network is unknown.
    Unknown,
    /// `except`: on an excepted network.
    OnExcepted,
    /// `except`: not on an excepted network (or unknown).
    NotOnExcepted,
}

impl PlaceReason {
    pub fn in_force(self) -> bool {
        !matches!(self, Self::NotOnListed | Self::Unknown | Self::OnExcepted)
    }
}

/// Is an item with these places in force here? (`_locked`, whether its
/// lock is closed, doesn't change the answer: going offline holds an
/// `only` item exactly when it is set to, `hold_offline`.)
pub fn place_verdict(places: &Places, here: &Here, _locked: bool) -> PlaceReason {
    let hit = |set: &BTreeSet<NetworkId>| !here.matched.is_disjoint(set);
    match places.effective() {
        Effective::Anywhere if places.needs_networks => PlaceReason::NeedsNetworks,
        Effective::Anywhere => PlaceReason::Anywhere,
        Effective::Except(set) => {
            if hit(set) {
                PlaceReason::OnExcepted
            } else {
                PlaceReason::NotOnExcepted
            }
        }
        Effective::Only(set) => {
            if hit(set) {
                PlaceReason::OnListed
            } else if here.confirmed {
                PlaceReason::NotOnListed
            } else if places.hold_offline
                && here
                    .last_confirmed
                    .as_ref()
                    .is_some_and(|last| !last.is_disjoint(set))
            {
                PlaceReason::HeldLastNetwork
            } else {
                PlaceReason::Unknown
            }
        }
    }
}

/// [`evaluate`], then items that are not in force where the computer is
/// become [`ItemStatus::Elsewhere`]. Off, finished and paused items keep
/// their status.
pub fn evaluate_here(
    state: &State,
    usage: &UsageLedger,
    now: &jiff::Zoned,
    here: &Here,
) -> Evaluation {
    let mut eval = evaluate(state, usage, now);
    for item in &state.items {
        if item.places.is_anywhere() {
            continue;
        }
        let Some(status) = eval.status.get_mut(&item.id) else {
            continue;
        };
        if matches!(
            status,
            ItemStatus::Disabled | ItemStatus::Finished | ItemStatus::Paused { .. }
        ) {
            continue;
        }
        let locked = item.is_locked(now.timestamp(), now.time_zone());
        if !place_verdict(&item.places, here, locked).in_force() {
            *status = ItemStatus::Elsewhere;
        }
    }
    eval
}

/// Classify a change of places. In force in more places tightens; in
/// fewer (or not provably more) loosens.
pub fn places_change(old: &Places, new: &Places) -> Change {
    let hold = match (old.hold_offline, new.hold_offline) {
        // Only matters while the item is `only` somewhere.
        (true, false) if matches!(new.effective(), Effective::Only(_)) => Change::Loosen,
        (false, true) => Change::Tighten,
        _ => Change::Neutral,
    };
    let networks = networks_change(old, new);
    if networks == Change::Loosen || hold == Change::Loosen {
        Change::Loosen
    } else if networks == Change::Tighten || hold == Change::Tighten {
        Change::Tighten
    } else {
        Change::Neutral
    }
}

fn networks_change(old: &Places, new: &Places) -> Change {
    use Effective as E;
    match (old.effective(), new.effective()) {
        (a, b) if a == b => Change::Neutral,
        (_, E::Anywhere) => Change::Tighten,
        (E::Anywhere, _) => Change::Loosen,
        (E::Only(a), E::Only(b)) if b.is_superset(a) => Change::Tighten,
        (E::Except(a), E::Except(b)) if b.is_subset(a) => Change::Tighten,
        // Switching between `only` and `except` is never provably
        // stricter: on two networks at once, `only` can be in force where
        // `except` is not.
        _ => Change::Loosen,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::item::{BlockItem, ItemId};
    use crate::lock::{Lock, LockKind};
    use proptest::prelude::*;

    fn id(s: &str) -> NetworkId {
        NetworkId(format!("net-{s}"))
    }
    fn set(v: &[&str]) -> BTreeSet<NetworkId> {
        v.iter().map(|s| id(s)).collect()
    }
    fn places(mode: PlaceMode, v: &[&str]) -> Places {
        Places {
            mode,
            networks: set(v),
            needs_networks: false,
            hold_offline: false,
        }
    }
    fn here(matched: &[&str], confirmed: bool, last: Option<&[&str]>) -> Here {
        Here {
            matched: set(matched),
            confirmed,
            last_confirmed: last.map(set),
        }
    }

    #[test]
    fn except_is_in_force_when_unknown() {
        let p = places(PlaceMode::Except, &["home"]);
        assert!(!place_verdict(&p, &here(&["home"], true, None), false).in_force());
        assert!(place_verdict(&p, &here(&["work"], true, None), false).in_force());
        assert!(place_verdict(&p, &here(&[], false, Some(&["home"])), false).in_force());
        assert!(place_verdict(&p, &here(&[], false, None), true).in_force());
    }

    #[test]
    fn only_holds_the_last_network_in_hardcore_mode() {
        let mut p = places(PlaceMode::Only, &["library"]);
        let at_library = here(&["library"], true, Some(&["library"]));
        assert_eq!(place_verdict(&p, &at_library, false), PlaceReason::OnListed);
        // Wi-Fi off after the library: by default that ends it, locked or not.
        let off = here(&[], false, Some(&["library"]));
        assert_eq!(place_verdict(&p, &off, true), PlaceReason::Unknown);
        assert_eq!(place_verdict(&p, &off, false), PlaceReason::Unknown);
        // Hardcore: held.
        p.hold_offline = true;
        assert_eq!(place_verdict(&p, &off, true), PlaceReason::HeldLastNetwork);
        assert_eq!(place_verdict(&p, &off, false), PlaceReason::HeldLastNetwork);
        // A different, confirmed network releases it.
        let cafe = here(&[], true, Some(&[]));
        assert_eq!(place_verdict(&p, &cafe, true), PlaceReason::NotOnListed);
        // Unknown after the café: not in force.
        let off2 = here(&[], false, Some(&[]));
        assert_eq!(place_verdict(&p, &off2, true), PlaceReason::Unknown);
    }

    #[test]
    fn needing_networks_is_anywhere() {
        let mut p = places(PlaceMode::Only, &["a"]);
        p = p.without(&id("a"));
        assert!(p.needs_networks);
        assert_eq!(p.effective(), Effective::Anywhere);
        assert_eq!(
            place_verdict(&p, &here(&[], true, None), false),
            PlaceReason::NeedsNetworks
        );
        assert!(p.validate().is_ok());
        // Picking networks again ends it.
        p.networks.insert(id("b"));
        p.normalize();
        assert!(!p.needs_networks);
        // `only` with nothing listed is refused.
        assert!(places(PlaceMode::Only, &[]).validate().is_err());
        assert!(places(PlaceMode::Except, &["a"]).validate().is_ok());
    }

    #[test]
    fn place_changes() {
        let any = Places::default();
        let only_a = places(PlaceMode::Only, &["a"]);
        let only_ab = places(PlaceMode::Only, &["a", "b"]);
        let exc_a = places(PlaceMode::Except, &["a"]);
        let exc_ab = places(PlaceMode::Except, &["a", "b"]);
        assert_eq!(places_change(&any, &only_a), Change::Loosen);
        assert_eq!(places_change(&only_a, &any), Change::Tighten);
        assert_eq!(places_change(&only_a, &only_ab), Change::Tighten);
        assert_eq!(places_change(&only_ab, &only_a), Change::Loosen);
        assert_eq!(places_change(&exc_ab, &exc_a), Change::Tighten);
        assert_eq!(places_change(&exc_a, &exc_ab), Change::Loosen);
        assert_eq!(places_change(&exc_a, &any), Change::Tighten);
        assert_eq!(places_change(&only_a, &exc_ab), Change::Loosen);
        assert_eq!(places_change(&exc_a, &only_a), Change::Loosen);
        let needs = only_a.without(&id("a"));
        assert_eq!(places_change(&only_a, &needs), Change::Tighten);
        assert_eq!(places_change(&needs, &only_a), Change::Loosen);
        assert_eq!(places_change(&needs, &any), Change::Neutral);
    }

    #[test]
    fn evaluate_marks_items_elsewhere() {
        let mut s = State::default();
        let mut i = BlockItem::new(ItemId(1), "work only");
        i.places = places(PlaceMode::Only, &["work"]);
        s.items.push(i);
        let now = jiff::civil::date(2026, 12, 7)
            .at(10, 0, 0, 0)
            .to_zoned(jiff::tz::TimeZone::UTC)
            .unwrap_or_else(|e| unreachable!("{e}"));
        let u = UsageLedger::default();
        let at_work = here(&["work"], true, None);
        let e = evaluate_here(&s, &u, &now, &at_work);
        assert!(e.status[&ItemId(1)].is_blocking());
        let e = evaluate_here(&s, &u, &now, &here(&[], true, None));
        assert_eq!(e.status[&ItemId(1)], ItemStatus::Elsewhere);
        // Disabled stays disabled.
        s.items[0].enabled = false;
        let e = evaluate_here(&s, &u, &now, &here(&[], true, None));
        assert_eq!(e.status[&ItemId(1)], ItemStatus::Disabled);
    }

    // ---- Soundness: a non-loosening change of places never takes an
    // item out of force in any situation (locked or not).

    const POOL: [&str; 3] = ["a", "b", "c"];

    fn subset(mask: u8) -> BTreeSet<NetworkId> {
        POOL.iter()
            .enumerate()
            .filter(|(i, _)| mask & (1 << i) != 0)
            .map(|(_, s)| id(s))
            .collect()
    }

    fn arb_places() -> impl Strategy<Value = Places> {
        (0u8..3, 0u8..8, any::<bool>(), any::<bool>()).prop_map(|(mode, mask, needs, hold)| {
            Places {
                mode: match mode {
                    0 => PlaceMode::Anywhere,
                    1 => PlaceMode::Only,
                    _ => PlaceMode::Except,
                },
                networks: subset(mask),
                needs_networks: needs,
                hold_offline: hold,
            }
        })
    }

    fn arb_here() -> impl Strategy<Value = Here> {
        (0u8..8, any::<bool>(), prop::option::of(0u8..8)).prop_map(|(m, confirmed, last)| Here {
            matched: subset(m),
            confirmed,
            last_confirmed: last.map(subset),
        })
    }

    fn item_with(p: Places, locked: bool) -> BlockItem {
        let mut i = BlockItem::new(ItemId(1), "p");
        i.places = p;
        if locked {
            i.lock = Lock::new(LockKind::Friend).ok();
        }
        i
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2000))]
        #[test]
        fn tightening_places_never_unblocks(
            old in arb_places(),
            new in arb_places(),
            situations in prop::collection::vec(arb_here(), 1..6),
            locked in any::<bool>(),
        ) {
            let now = jiff::civil::date(2026, 12, 7)
                .at(10, 0, 0, 0)
                .to_zoned(jiff::tz::TimeZone::UTC)
                .unwrap_or_else(|e| unreachable!("{e}"));
            let a = item_with(old.clone(), locked);
            let b = item_with(new.clone(), locked);
            let c = crate::authz::classify_item_update(&a, &b, now.timestamp(), now.time_zone());
            prop_assert_eq!(c, places_change(&old, &new));
            if c != Change::Loosen {
                for h in &situations {
                    let before = place_verdict(&old, h, locked).in_force();
                    let after = place_verdict(&new, h, locked).in_force();
                    prop_assert!(!before || after, "{:?} -> {:?} classified {:?} but left force at {:?}", old, new, c, h);
                    // The same through the whole evaluation.
                    let u = UsageLedger::default();
                    let mut sa = State::default();
                    sa.items.push(a.clone());
                    let mut sb = State::default();
                    sb.items.push(b.clone());
                    let ea = evaluate_here(&sa, &u, &now, h);
                    let eb = evaluate_here(&sb, &u, &now, h);
                    prop_assert!(!ea.status[&ItemId(1)].is_blocking() || eb.status[&ItemId(1)].is_blocking());
                }
            }
        }

        /// In hardcore mode, unknown or disconnected never takes an item
        /// out of force when the last confirmed network kept it in force.
        #[test]
        fn going_offline_never_loosens_a_hardcore_item(mut p in arb_places(), mut h in arb_here()) {
            p.hold_offline = true;
            h.confirmed = true;
            let before = place_verdict(&p, &h, true).in_force();
            let offline = Here {
                matched: BTreeSet::new(),
                confirmed: false,
                last_confirmed: Some(h.matched.clone()),
            };
            prop_assert!(!before || place_verdict(&p, &offline, true).in_force());
        }
    }
}
