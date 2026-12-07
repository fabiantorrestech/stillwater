//! The watcher's view of the policy and the decisions it makes from it.

use serde_json::{Value, json};
use stillwater_core::engine::{self, Evaluation, PageVerdict, PresetLibrary};
use stillwater_core::item::{ItemId, ItemKind, State};
use stillwater_core::web::{Page, WebPattern};
use stillwater_proto::ext::BlockPage;
use stillwater_proto::watch::Snapshot;

#[derive(Debug, Default)]
pub struct Policy {
    pub rev: u64,
    pub state: State,
    pub eval: Evaluation,
    pub presets: PresetLibrary,
    pub have_snapshot: bool,
    pub presets_rev: u64,
    /// Doom-scroll packs by id (`data/packs/*.json`).
    pub packs: std::collections::BTreeMap<String, Value>,
    /// Version of the extension Stillwater installed; older copies in a
    /// browser ask the browser to update.
    pub extension_version: Option<String>,
    /// Items held back by a re-entry wait, and until when.
    pub reentry: std::collections::BTreeMap<ItemId, jiff::Timestamp>,
}

/// Rule priorities: a blocker's redirect beats a focus item's allow, which
/// beats the focus item's catch-all.
const PRI_FOCUS_ALL: u32 = 1;
const PRI_FOCUS_ALLOW: u32 = 2;
const PRI_BLOCKER: u32 = 3;
/// Rule ids: blocker = item id * 10 + 1, focus = item id * 10 + 2/3.
const BLOCK_PAGE: &str = "/pages/block.html";

impl Policy {
    pub fn apply(&mut self, s: Snapshot) {
        self.rev = s.rev;
        self.state = s.state;
        self.eval = Evaluation { status: s.status };
        self.reentry = s.reentry;
        self.have_snapshot = true;
    }

    pub fn verdict(&self, url: &str, title: Option<&str>, channel: Option<String>) -> PageVerdict {
        if !self.have_snapshot {
            return PageVerdict::Allow;
        }
        match Page::parse(url, title) {
            Some(p) => engine::page_verdict(
                &self.state,
                &self.eval,
                &self.presets,
                &p.with_channel(channel),
            ),
            None => PageVerdict::Allow,
        }
    }

    pub fn block_page(&self, id: ItemId) -> Option<BlockPage> {
        let item = self.state.item(id)?;
        let status = self.eval.status.get(&id);
        let until = match status {
            Some(stillwater_core::ItemStatus::Blocking { until }) => until.map(|t| t.to_string()),
            _ => None,
        };
        let prompt = match (status, &item.prompt) {
            (
                Some(stillwater_core::ItemStatus::Gated {
                    remaining_secs,
                    sessions_left,
                    wait_started,
                }),
                Some(p),
            ) => Some(stillwater_proto::ext::PromptPage {
                wait_secs: p.wait_secs,
                ask_intent: p.ask_intent,
                max_minutes: p.max_minutes,
                remaining_secs: *remaining_secs,
                sessions_left: *sessions_left,
                min_intent_chars: self.state.settings.min_intent_chars,
                wait_started: wait_started.map(|t| t.to_string()),
            }),
            _ => None,
        };
        Some(BlockPage {
            item: id.0,
            name: item.name.clone(),
            reminders: item.reminders.clone(),
            until,
            overlay: item.web_action == stillwater_core::item::WebAction::Overlay,
            prompt,
            break_minutes: item.breaks.map(|b| b.minutes),
            reason: matches!(status, Some(stillwater_core::ItemStatus::Blocking { .. }))
                .then(|| self.reentry.get(&id))
                .flatten()
                .map(|_| "reentry".to_owned()),
        })
    }

    /// Network rules for the extension: plain domains of blocking items, so
    /// blocking keeps working if the watcher is unreachable. Everything more
    /// detailed (paths, keywords, titles, allowances) is decided per page.
    pub fn dnr_rules(&self) -> Vec<Value> {
        let mut rules = Vec::new();
        for item in &self.state.items {
            if !self
                .eval
                .status
                .get(&item.id)
                .is_some_and(stillwater_core::ItemStatus::is_blocking)
            {
                continue;
            }
            let base = item.id.0 * 10;
            // The page can't ask what blocked it (the address is gone), so
            // the rule carries the block's name, reminders and breaks.
            let mut query = format!("item={}&name={}", item.id.0, query_escape(&item.name));
            for r in &item.reminders {
                query.push_str("&r=");
                query.push_str(&query_escape(r));
            }
            if let Some(b) = item.breaks {
                query.push_str("&break=");
                query.push_str(&b.minutes.to_string());
            }
            let redirect = json!({ "type": "redirect", "redirect": { "extensionPath": format!("{BLOCK_PAGE}?{query}") } });
            let allow_domains: Vec<&str> = item
                .web
                .allow
                .iter()
                .filter_map(WebPattern::whole_domain)
                .collect();
            match item.kind {
                ItemKind::Blocker => {
                    let domains: Vec<&str> = item
                        .web
                        .block
                        .iter()
                        .filter_map(WebPattern::whole_domain)
                        .collect();
                    if domains.is_empty() {
                        continue;
                    }
                    let mut cond = json!({ "requestDomains": domains, "resourceTypes": ["main_frame", "sub_frame"] });
                    if !allow_domains.is_empty() {
                        cond["excludedRequestDomains"] = json!(allow_domains);
                    }
                    rules.push(json!({ "id": base + 1, "priority": PRI_BLOCKER, "action": redirect, "condition": cond }));
                }
                ItemKind::Focus => {
                    rules.push(json!({
                        "id": base + 2, "priority": PRI_FOCUS_ALL, "action": redirect,
                        "condition": { "regexFilter": "^https?://", "resourceTypes": ["main_frame"] }
                    }));
                    if !allow_domains.is_empty() {
                        rules.push(json!({
                            "id": base + 3, "priority": PRI_FOCUS_ALLOW, "action": { "type": "allow" },
                            "condition": { "requestDomains": allow_domains, "resourceTypes": ["main_frame"] }
                        }));
                    }
                }
            }
        }
        rules
    }

    /// The image filter is on now: always, or (when set to work only with
    /// blocks) while a block with "blur images" is in force.
    pub fn image_filter_on(&self) -> bool {
        let f = &self.state.settings.image_filter;
        f.enabled
            && (!f.only_with_blocks
                || self.state.items.iter().any(|i| {
                    i.image_blur
                        && self.eval.status.get(&i.id).is_some_and(|s| {
                            matches!(
                                s,
                                stillwater_core::ItemStatus::Blocking { .. }
                                    | stillwater_core::ItemStatus::Gated { .. }
                                    | stillwater_core::ItemStatus::Allowed { .. }
                            )
                        })
                }))
    }

    /// Content features the extension applies inside pages.
    pub fn features(&self) -> Value {
        let s = &self.state.settings;
        let packs: Vec<&Value> = s.packs.iter().filter_map(|id| self.packs.get(id)).collect();
        json!({ "safe_search": s.safe_search, "block_file_urls": s.block_file_urls, "packs": packs, "image_filter": self.image_filter_on(), "clock_24h": s.clock_24h, "private_windows": s.private_windows, "extension_version": self.extension_version })
    }

    pub fn fail_closed(&self) -> bool {
        self.state.settings.extension_enforcement
    }
}

/// Percent-encode a query-string value.
fn query_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(char::from(HEX[usize::from(b >> 4)]));
            out.push(char::from(HEX[usize::from(b & 15)]));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use stillwater_core::item::BlockItem;

    #[test]
    fn image_filter_only_with_blocks() {
        let mut s = State::default();
        s.settings.image_filter.enabled = true;
        s.settings.image_filter.only_with_blocks = true;
        let mut b = BlockItem::new(ItemId(1), "adult");
        b.image_blur = true;
        s.items = vec![b];
        let mut status = std::collections::BTreeMap::new();
        status.insert(ItemId(1), stillwater_core::ItemStatus::Disabled);
        let mut p = Policy::default();
        p.apply(Snapshot {
            rev: 1,
            state: s.clone(),
            status: status.clone(),
            presets_rev: 0,
            reentry: std::collections::BTreeMap::new(),
        });
        assert!(!p.image_filter_on());
        status.insert(
            ItemId(1),
            stillwater_core::ItemStatus::Blocking { until: None },
        );
        p.apply(Snapshot {
            rev: 2,
            state: s,
            status,
            presets_rev: 0,
            reentry: std::collections::BTreeMap::new(),
        });
        assert!(p.image_filter_on());
        assert_eq!(p.features()["image_filter"], true);
    }

    #[test]
    fn block_page_says_when_a_reentry_wait_ends() {
        let s = State {
            items: vec![BlockItem::new(ItemId(1), "yt")],
            ..State::default()
        };
        let until = jiff::Timestamp::from_second(1_800_000_600).unwrap_or_default();
        let mut status = std::collections::BTreeMap::new();
        status.insert(
            ItemId(1),
            stillwater_core::ItemStatus::Blocking { until: Some(until) },
        );
        let mut p = Policy::default();
        p.apply(Snapshot {
            rev: 1,
            state: s.clone(),
            status: status.clone(),
            presets_rev: 0,
            reentry: [(ItemId(1), until)].into(),
        });
        let page = p.block_page(ItemId(1)).unwrap_or_else(|| unreachable!());
        assert_eq!(page.reason.as_deref(), Some("reentry"));
        assert_eq!(page.until, Some(until.to_string()));
        let j = serde_json::to_value(&page).unwrap_or_default();
        assert_eq!(j["reason"], "reentry");
        // Any other block: no reason (and none in the JSON).
        p.apply(Snapshot {
            rev: 2,
            state: s,
            status,
            presets_rev: 0,
            reentry: std::collections::BTreeMap::new(),
        });
        let page = p.block_page(ItemId(1)).unwrap_or_else(|| unreachable!());
        assert!(page.reason.is_none());
        assert!(
            serde_json::to_value(&page)
                .unwrap_or_default()
                .get("reason")
                .is_none()
        );
    }

    #[test]
    fn dnr_rules_for_blocker_and_focus() {
        let mut s = State::default();
        let mut b = BlockItem::new(ItemId(1), "b");
        b.web
            .block
            .insert(WebPattern::parse("reddit.com").unwrap_or_else(|e| unreachable!("{e}")));
        b.web.block.insert(
            WebPattern::parse("youtube.com/shorts").unwrap_or_else(|e| unreachable!("{e}")),
        );
        let mut f = BlockItem::new(ItemId(2), "f");
        f.kind = ItemKind::Focus;
        f.web
            .allow
            .insert(WebPattern::parse("docs.rs").unwrap_or_else(|e| unreachable!("{e}")));
        s.items = vec![b, f];
        let mut status = std::collections::BTreeMap::new();
        status.insert(
            ItemId(1),
            stillwater_core::ItemStatus::Blocking { until: None },
        );
        status.insert(
            ItemId(2),
            stillwater_core::ItemStatus::Blocking { until: None },
        );
        let mut p = Policy::default();
        p.apply(Snapshot {
            rev: 1,
            state: s,
            status,
            presets_rev: 0,
            reentry: std::collections::BTreeMap::new(),
        });
        let rules = p.dnr_rules();
        assert_eq!(rules.len(), 3);
        assert_eq!(
            rules[0]["action"]["redirect"]["extensionPath"],
            "/pages/block.html?item=1&name=b"
        );
        assert_eq!(query_escape("Adult & más"), "Adult%20%26%20m%C3%A1s");
        assert_eq!(
            rules[0]["condition"]["requestDomains"],
            json!(["reddit.com"])
        );
        assert_eq!(rules[2]["action"]["type"], "allow");
    }
}
