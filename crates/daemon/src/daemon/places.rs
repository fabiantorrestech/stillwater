//! "Where": the daemon side of items that depend on the network.
//!
//! Detection runs on the tick, only while some item has places: a cheap
//! fingerprint (route table, Wi-Fi link state) every second, and the full
//! check when it changes or every [`RECHECK_SECS`].

use std::collections::{BTreeMap, BTreeSet};

use jiff::{SignedDuration, Timestamp};
use stillwater_core::Change;
use stillwater_core::item::BlockItem;
use stillwater_core::place::{Effective, Here, NetworkId, PlaceMode, place_verdict, places_change};
use stillwater_proto::{
    Backup, ConnectionView, ErrorCode, ItemPlacesView, NetworkCandidate, NetworkKind, NetworkRef,
    NetworkStatusView, NetworksView, Reply, SavedNetworkView, SealedNetworks,
};
use stillwater_sys::netid::{Link, WifiAp};
use tracing::{info, warn};

use super::{Daemon, Res, bad, internal, locked};
use crate::netstore::{
    MAX_BSSIDS, MAX_NETWORKS, NetStore, OpenError, SavedKind, SavedNetwork, open_with_password,
    seal_with_password, validate_label,
};

/// Full check at least this often while places are in use.
const RECHECK_SECS: i64 = 15;
/// After a failed check, wait this long before the next one.
const RETRY_SECS: i64 = 30;
/// Shortest backup password.
pub const MIN_BACKUP_PASSWORD_CHARS: usize = 8;

/// How one connection compares with the saved networks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LinkMatch {
    /// These saved networks.
    Saved(Vec<NetworkId>),
    /// Identified, and not a saved network.
    Other,
    /// A saved Wi-Fi name through an unknown access point (or a saved
    /// gateway on another subnet): not sure, so not confirmed.
    Ambiguous(NetworkId),
    /// Not identifiable right now.
    Unidentified,
}

/// Compare the active connections with the saved networks. Confirmed
/// only when there is a connection and every one was identified.
pub(crate) fn identify(
    saved: &[SavedNetwork],
    links: &[Link],
) -> (BTreeSet<NetworkId>, bool, Vec<LinkMatch>) {
    let per: Vec<LinkMatch> = links
        .iter()
        .map(|l| match l {
            Link::Wifi { ssid, bssid, .. } => {
                let same_name: Vec<&SavedNetwork> = saved
                    .iter()
                    .filter(|n| matches!(&n.kind, SavedKind::Wifi { ssid: s, .. } if s == ssid))
                    .collect();
                let hits: Vec<NetworkId> = same_name
                    .iter()
                    .filter(|n| matches!(&n.kind, SavedKind::Wifi { bssids, .. } if bssids.contains(bssid)))
                    .map(|n| n.id.clone())
                    .collect();
                match (hits.is_empty(), same_name.first()) {
                    (false, _) => LinkMatch::Saved(hits),
                    (true, Some(n)) => LinkMatch::Ambiguous(n.id.clone()),
                    (true, None) => LinkMatch::Other,
                }
            }
            Link::Wired {
                gateway_mac: Some(mac),
                subnet: Some(sub),
                ..
            } => {
                let sub = sub.to_string();
                let same_mac: Vec<&SavedNetwork> = saved
                    .iter()
                    .filter(|n| matches!(&n.kind, SavedKind::Wired { gateway_mac, .. } if gateway_mac == mac))
                    .collect();
                let hits: Vec<NetworkId> = same_mac
                    .iter()
                    .filter(|n| matches!(&n.kind, SavedKind::Wired { subnet, .. } if *subnet == sub))
                    .map(|n| n.id.clone())
                    .collect();
                match (hits.is_empty(), same_mac.first()) {
                    (false, _) => LinkMatch::Saved(hits),
                    (true, Some(n)) => LinkMatch::Ambiguous(n.id.clone()),
                    (true, None) => LinkMatch::Other,
                }
            }
            Link::Wired { .. } | Link::Unidentified { .. } => LinkMatch::Unidentified,
        })
        .collect();
    let matched = per
        .iter()
        .filter_map(|m| match m {
            LinkMatch::Saved(ids) => Some(ids.iter().cloned()),
            _ => None,
        })
        .flatten()
        .collect();
    let confirmed = !per.is_empty()
        && per
            .iter()
            .all(|m| matches!(m, LinkMatch::Saved(_) | LinkMatch::Other));
    (matched, confirmed, per)
}

/// The daemon's view of where the computer is.
#[derive(Debug)]
pub struct PlaceState {
    pub store: NetStore,
    pub here: Here,
    links: Vec<Link>,
    per_link: Vec<LinkMatch>,
    checked_at: Option<Timestamp>,
    next_check: Option<Timestamp>,
    fingerprint: Option<u64>,
    error: Option<String>,
}

impl PlaceState {
    pub fn load(dir: &std::path::Path) -> Self {
        let store = NetStore::load(dir);
        let here = Here {
            last_confirmed: store.data.last_confirmed.clone(),
            ..Here::default()
        };
        Self {
            store,
            here,
            links: Vec::new(),
            per_link: Vec::new(),
            checked_at: None,
            next_check: None,
            fingerprint: None,
            error: None,
        }
    }
}

fn kind_of(n: &SavedNetwork) -> NetworkKind {
    match n.kind {
        SavedKind::Wifi { .. } => NetworkKind::Wifi,
        SavedKind::Wired { .. } => NetworkKind::Wired,
    }
}

fn name_of(n: &SavedNetwork) -> String {
    match &n.kind {
        SavedKind::Wifi { ssid, .. } => ssid.clone(),
        SavedKind::Wired { subnet, .. } => subnet.clone(),
    }
}

fn hex(s: &str) -> String {
    use std::fmt::Write;
    s.bytes().fold(String::new(), |mut o, b| {
        let _ = write!(o, "{b:02x}");
        o
    })
}

/// What `list_networks` offers, built from a fresh look.
fn candidates(
    saved: &[SavedNetwork],
    links: &[Link],
    aps: &[WifiAp],
) -> (Vec<NetworkCandidate>, Vec<NetworkCandidate>) {
    let wifi = |ssid: &str, connected: bool, device: &str, extra: Option<&str>| {
        let mut bssids: BTreeSet<String> = aps
            .iter()
            .filter(|a| a.ssid == ssid)
            .map(|a| a.bssid.clone())
            .collect();
        bssids.extend(extra.map(str::to_owned));
        let signal = aps
            .iter()
            .filter(|a| a.ssid == ssid)
            .map(|a| a.signal)
            .max();
        let same: Vec<&SavedNetwork> = saved
            .iter()
            .filter(|n| matches!(&n.kind, SavedKind::Wifi { ssid: s, .. } if s == ssid))
            .collect();
        let full = same.iter().find(
            |n| matches!(&n.kind, SavedKind::Wifi { bssids: b, .. } if b.is_superset(&bssids)),
        );
        NetworkCandidate {
            key: format!("wifi:{}", hex(ssid)),
            kind: NetworkKind::Wifi,
            name: ssid.to_owned(),
            connected,
            ssid: Some(ssid.to_owned()),
            bssids: bssids.into_iter().collect(),
            signal,
            device: device.to_owned(),
            gateway_ip: None,
            subnet: None,
            saved_as: full.map(|n| n.id.clone()),
            partly_saved_as: if full.is_none() {
                same.first().map(|n| n.id.clone())
            } else {
                None
            },
            can_save: true,
        }
    };
    let mut current = Vec::new();
    for l in links {
        match l {
            Link::Wifi {
                device,
                ssid,
                bssid,
            } => current.push(wifi(ssid, true, device, Some(bssid))),
            Link::Wired {
                device,
                gateway,
                gateway_mac,
                subnet,
            } => {
                let sub = subnet.map(|s| s.to_string());
                let same_mac = |n: &&SavedNetwork| matches!(&n.kind, SavedKind::Wired { gateway_mac: m, .. } if Some(m) == gateway_mac.as_ref());
                let full = saved.iter().filter(same_mac).find(
                    |n| matches!(&n.kind, SavedKind::Wired { subnet: s, .. } if Some(s) == sub.as_ref()),
                );
                current.push(NetworkCandidate {
                    key: format!("wired:{device}"),
                    kind: NetworkKind::Wired,
                    name: format!("Wired ({device})"),
                    connected: true,
                    ssid: None,
                    bssids: Vec::new(),
                    signal: None,
                    device: device.clone(),
                    gateway_ip: Some(gateway.to_string()),
                    subnet: sub.clone(),
                    saved_as: full.map(|n| n.id.clone()),
                    partly_saved_as: if full.is_none() {
                        saved.iter().find(same_mac).map(|n| n.id.clone())
                    } else {
                        None
                    },
                    can_save: gateway_mac.is_some() && subnet.is_some(),
                });
            }
            Link::Unidentified { .. } => {}
        }
    }
    let connected: BTreeSet<&str> = links
        .iter()
        .filter_map(|l| match l {
            Link::Wifi { ssid, .. } => Some(ssid.as_str()),
            _ => None,
        })
        .collect();
    let mut seen = BTreeSet::new();
    let mut nearby: Vec<NetworkCandidate> = aps
        .iter()
        .filter(|a| !a.ssid.is_empty() && !connected.contains(a.ssid.as_str()))
        .filter(|a| seen.insert(a.ssid.clone()))
        .map(|a| wifi(&a.ssid, false, &a.device, None))
        .collect();
    nearby.sort_by_key(|c| std::cmp::Reverse(c.signal));
    (current, nearby)
}

/// A backup's networks, as sealed: the saved networks themselves.
fn sealed_payload(networks: &[SavedNetwork]) -> Result<Vec<u8>, String> {
    serde_json::to_vec(networks).map_err(|e| e.to_string())
}

impl Daemon {
    /// Any item depends on the network.
    fn uses_places(&self) -> bool {
        self.state.items.iter().any(|i| !i.places.is_anywhere())
    }

    /// At start: networks an item names but the store no longer has (a
    /// lost or unreadable networks file) are dropped; an item left with
    /// none needs networks again and is in force everywhere.
    pub(super) fn reconcile_places(&mut self) {
        if self.places.store.unavailable {
            return; // keep every rule's networks until the file can be read
        }
        let ids = self.places.store.ids();
        let mut changed = false;
        for item in &mut self.state.items {
            let missing: Vec<NetworkId> = item
                .places
                .networks
                .iter()
                .filter(|n| !ids.contains(*n))
                .cloned()
                .collect();
            for m in missing {
                item.places = item.places.without(&m);
                changed = true;
                warn!(id = %item.id, network = %m, "saved network missing; block needs its networks picked again");
            }
        }
        if changed && let Err(e) = self.persist() {
            warn!(error = ?e, "could not save the state");
        }
    }

    /// Look at the network if it is time; called every tick.
    pub(super) fn observe_network(&mut self, now: Timestamp) {
        if !self.uses_places() {
            return;
        }
        let fp = self.backends.net.fingerprint();
        let due =
            self.places.next_check.is_none_or(|t| now >= t) || self.places.fingerprint != Some(fp);
        if !due {
            return;
        }
        self.places.fingerprint = Some(fp);
        let links = self.backends.net.links();
        let ok = links.is_ok();
        self.apply_links(links, now);
        let wait = if ok { RECHECK_SECS } else { RETRY_SECS };
        self.places.next_check = now.checked_add(SignedDuration::from_secs(wait)).ok();
    }

    /// Take a fresh look at the connections into account.
    fn apply_links(&mut self, links: std::io::Result<Vec<Link>>, now: Timestamp) {
        let p = &mut self.places;
        p.checked_at = Some(now);
        let (links, error) = match links {
            Ok(l) => (l, None),
            Err(e) => (Vec::new(), Some(e.to_string())),
        };
        let (matched, confirmed, per) = identify(&p.store.data.networks, &links);
        let confirmed = confirmed && error.is_none();
        if p.here.matched != matched || p.here.confirmed != confirmed {
            info!(
                confirmed,
                saved_networks = matched.len(),
                connections = links.len(),
                "network changed"
            );
        }
        if error.is_some() && p.error.is_none() {
            warn!(error = ?error, "network detection failed");
        }
        p.here.matched = matched;
        p.here.confirmed = confirmed;
        p.links = links;
        p.per_link = per;
        p.error = error;
        if confirmed && p.here.last_confirmed.as_ref() != Some(&p.here.matched) {
            p.here.last_confirmed = Some(p.here.matched.clone());
            p.store.data.last_confirmed = p.here.last_confirmed.clone();
            if let Err(e) = p.store.save() {
                warn!(error = %e, "could not save the saved networks");
            }
        }
    }

    fn net_ref(&self, id: &NetworkId) -> NetworkRef {
        match self.places.store.get(id) {
            Some(n) => NetworkRef {
                id: id.clone(),
                label: n.label.clone(),
                kind: kind_of(n),
                name: name_of(n),
            },
            None => NetworkRef {
                id: id.clone(),
                label: "(forgotten network)".into(),
                kind: NetworkKind::Wifi,
                name: String::new(),
            },
        }
    }

    /// Normalise and check an item's places before saving it.
    pub(super) fn check_places(&self, item: &mut BlockItem) -> Result<(), (ErrorCode, String)> {
        item.places.normalize();
        item.places.validate().map_err(|e| bad(e.to_string()))?;
        if let Some(n) = item
            .places
            .networks
            .iter()
            .find(|n| self.places.store.get(n).is_none())
        {
            return Err(bad(format!("no saved network {n}")));
        }
        Ok(())
    }

    pub(super) fn item_places_view(
        &self,
        item: &BlockItem,
        now: Timestamp,
    ) -> Option<ItemPlacesView> {
        if item.places.is_anywhere() {
            return None;
        }
        let reason = place_verdict(
            &item.places,
            &self.places.here,
            item.is_locked(now, &self.tz),
        );
        Some(ItemPlacesView {
            mode: item.places.mode,
            networks: item
                .places
                .networks
                .iter()
                .map(|n| self.net_ref(n))
                .collect(),
            needs_networks: item.places.needs_networks,
            in_force_here: reason.in_force(),
            reason,
        })
    }

    pub(super) fn network_status(&self) -> NetworkStatusView {
        let p = &self.places;
        let refs = |ids: &BTreeSet<NetworkId>| ids.iter().map(|i| self.net_ref(i)).collect();
        NetworkStatusView {
            checked: self.uses_places() && p.checked_at.is_some(),
            confirmed: p.here.confirmed,
            connections: p
                .links
                .iter()
                .zip(p.per_link.iter())
                .map(|(l, m)| {
                    let (kind, device, name) = match l {
                        Link::Wifi { device, ssid, .. } => {
                            (Some(NetworkKind::Wifi), device.clone(), ssid.clone())
                        }
                        Link::Wired { device, subnet, .. } => (
                            Some(NetworkKind::Wired),
                            device.clone(),
                            subnet.map(|s| s.to_string()).unwrap_or_default(),
                        ),
                        Link::Unidentified { device } => (None, device.clone(), String::new()),
                    };
                    ConnectionView {
                        kind,
                        device,
                        name,
                        saved: match m {
                            LinkMatch::Saved(ids) => ids.first().map(|i| self.net_ref(i)),
                            _ => None,
                        },
                        unknown_access_point_of: match m {
                            LinkMatch::Ambiguous(id) => Some(self.net_ref(id)),
                            _ => None,
                        },
                    }
                })
                .collect(),
            here: refs(&p.here.matched),
            last_confirmed: p.here.last_confirmed.as_ref().map(refs).unwrap_or_default(),
            checked_at: p.checked_at,
            error: p.error.clone(),
        }
    }

    fn saved_view(&self, n: &SavedNetwork) -> SavedNetworkView {
        let (ssid, bssids, gateway_ip, subnet) = match &n.kind {
            SavedKind::Wifi { ssid, bssids } => (
                Some(ssid.clone()),
                bssids.iter().cloned().collect(),
                None,
                None,
            ),
            SavedKind::Wired {
                gateway_ip, subnet, ..
            } => (
                None,
                Vec::new(),
                Some(gateway_ip.clone()),
                Some(subnet.clone()),
            ),
        };
        SavedNetworkView {
            id: n.id.clone(),
            label: n.label.clone(),
            kind: kind_of(n),
            ssid,
            bssids,
            gateway_ip,
            subnet,
            saved_at: n.saved_at,
            here: self.places.here.matched.contains(&n.id),
            used_by: self
                .state
                .items
                .iter()
                .filter(|i| i.places.networks.contains(&n.id))
                .map(|i| i.id)
                .collect(),
        }
    }

    /// A fresh look at the connections and Wi-Fi in range.
    fn look(&mut self, now: Timestamp) -> (Vec<Link>, Vec<WifiAp>) {
        let links = self.backends.net.links();
        let aps = self.backends.net.nearby().unwrap_or_else(|e| {
            warn!(error = %e, "could not list Wi-Fi networks");
            Vec::new()
        });
        let current = links.as_ref().map(Clone::clone).unwrap_or_default();
        self.apply_links(links, now);
        (current, aps)
    }

    pub(super) fn list_networks(
        &mut self,
        rescan: bool,
        saved_only: bool,
        now: Timestamp,
    ) -> Reply {
        if rescan && let Err(e) = self.backends.net.rescan() {
            // NetworkManager refuses scans in quick succession; not fatal.
            info!(error = %e, "Wi-Fi rescan not started");
        }
        // Asking NetworkManager can take seconds while everything else
        // waits: not when only the saved networks are wanted.
        let (links, aps) = if saved_only {
            (Vec::new(), Vec::new())
        } else {
            self.look(now)
        };
        let (current, nearby) = candidates(&self.places.store.data.networks, &links, &aps);
        let mut status = self.network_status();
        status.checked = true;
        Reply::Networks(NetworksView {
            status,
            current,
            nearby,
            saved: self
                .places
                .store
                .data
                .networks
                .iter()
                .map(|n| self.saved_view(n))
                .collect(),
        })
    }

    fn save_places(&mut self) -> Result<(), (ErrorCode, String)> {
        self.places.store.save().map_err(internal)
    }

    pub(super) fn save_network(
        &mut self,
        key: &str,
        label: &str,
        add_to: Option<&NetworkId>,
        now: Timestamp,
    ) -> Res {
        if self.places.store.unavailable {
            return Err(internal(
                "the saved networks can't be read right now, so they can't be changed",
            ));
        }
        let label = label.trim();
        if add_to.is_none() || !label.is_empty() {
            validate_label(label).map_err(bad)?;
        }
        let (links, aps) = self.look(now);
        let (current, nearby) = candidates(&self.places.store.data.networks, &links, &aps);
        let c = current
            .into_iter()
            .chain(nearby)
            .find(|c| c.key == key)
            .ok_or_else(|| bad("that network is not in range any more; list networks again"))?;
        if !c.can_save {
            return Err(bad(
                "this connection cannot be identified yet (the gateway's hardware address is unknown); try again in a moment",
            ));
        }
        if let Some(target) = add_to {
            return self.add_access_points(&c, target, label, now);
        }
        if let Some(id) = &c.saved_as {
            return self.saved_reply(id);
        }
        if self.places.store.data.networks.len() >= MAX_NETWORKS {
            return Err(bad(format!("at most {MAX_NETWORKS} saved networks")));
        }
        let kind = match c.kind {
            NetworkKind::Wifi => SavedKind::Wifi {
                ssid: c.ssid.clone().unwrap_or_default(),
                bssids: c.bssids.iter().take(MAX_BSSIDS).cloned().collect(),
            },
            NetworkKind::Wired => {
                let mac = links.iter().find_map(|l| match l {
                    Link::Wired {
                        device,
                        gateway_mac: Some(m),
                        ..
                    } if *device == c.device => Some(m.clone()),
                    _ => None,
                });
                SavedKind::Wired {
                    gateway_mac: mac
                        .ok_or_else(|| bad("the gateway's hardware address is unknown"))?,
                    gateway_ip: c.gateway_ip.clone().unwrap_or_default(),
                    subnet: c.subnet.clone().unwrap_or_default(),
                }
            }
        };
        let n = SavedNetwork {
            id: self.places.store.new_id(),
            label: label.to_owned(),
            kind,
            saved_at: now,
        };
        n.validate().map_err(bad)?;
        let view_id = n.id.clone();
        self.places.store.data.networks.push(n);
        self.save_places()?;
        self.refresh_matches();
        info!(network = %view_id, "network saved");
        self.saved_reply(&view_id)
    }

    fn saved_reply(&self, id: &NetworkId) -> Res {
        let network = self
            .places
            .store
            .get(id)
            .map(|n| self.saved_view(n))
            .ok_or_else(|| internal("network vanished"))?;
        Ok(Reply::NetworkSaved { network })
    }

    /// Add a Wi-Fi candidate's access points to the saved network
    /// `target` of the same name.
    fn add_access_points(
        &mut self,
        c: &NetworkCandidate,
        target: &NetworkId,
        label: &str,
        now: Timestamp,
    ) -> Res {
        let bssids: BTreeSet<String> = c.bssids.iter().cloned().collect();
        let n = self
            .places
            .store
            .get(target)
            .ok_or_else(|| (ErrorCode::NotFound, format!("no saved network {target}")))?;
        let SavedKind::Wifi { ssid, bssids: old } = &n.kind else {
            return Err(bad("access points can only be added to a Wi-Fi network"));
        };
        if c.ssid.as_deref() != Some(ssid.as_str()) {
            return Err(bad("that is a different Wi-Fi name"));
        }
        if old.union(&bssids).count() > MAX_BSSIDS {
            return Err(bad("too many access points for one network"));
        }
        // More access points match in more places: that loosens an
        // "except on" block.
        if !old.is_superset(&bssids)
            && let Some(i) = self.state.items.iter().find(|i| {
                matches!(i.places.effective(), Effective::Except(s) if s.contains(target))
                    && i.is_locked(now, &self.tz)
            })
        {
            return Err(locked(&format!("item {} ({})", i.id, i.name)));
        }
        let n = self
            .places
            .store
            .get_mut(target)
            .ok_or_else(|| internal("network vanished"))?;
        if let SavedKind::Wifi { bssids: old, .. } = &mut n.kind {
            old.extend(bssids);
        }
        if !label.is_empty() {
            label.clone_into(&mut n.label);
        }
        self.save_places()?;
        self.refresh_matches();
        info!(network = %target, "access points added to a saved network");
        self.saved_reply(target)
    }

    /// Re-match the last seen connections after the saved list changed.
    fn refresh_matches(&mut self) {
        let p = &mut self.places;
        let (matched, confirmed, per) = identify(&p.store.data.networks, &p.links);
        p.here.matched = matched;
        p.here.confirmed = confirmed && p.error.is_none();
        p.per_link = per;
    }

    pub(super) fn rename_network(&mut self, id: &NetworkId, label: &str) -> Res {
        if self.places.store.unavailable {
            return Err(internal(
                "the saved networks can't be read right now, so they can't be changed",
            ));
        }
        let label = label.trim();
        validate_label(label).map_err(bad)?;
        let n = self
            .places
            .store
            .get_mut(id)
            .ok_or_else(|| (ErrorCode::NotFound, format!("no saved network {id}")))?;
        label.clone_into(&mut n.label);
        self.save_places()?;
        Ok(Reply::Done)
    }

    pub(super) fn forget_network(&mut self, id: &NetworkId, now: Timestamp) -> Res {
        if self.places.store.unavailable {
            return Err(internal(
                "the saved networks can't be read right now, so they can't be changed",
            ));
        }
        if self.places.store.get(id).is_none() {
            return Err((ErrorCode::NotFound, format!("no saved network {id}")));
        }
        for i in &self.state.items {
            if i.places.networks.contains(id)
                && places_change(&i.places, &i.places.without(id)) == Change::Loosen
                && i.is_locked(now, &self.tz)
            {
                return Err(locked(&format!(
                    "rule {} ({}), which uses this network,",
                    i.id, i.name
                )));
            }
        }
        let mut touched = false;
        for i in &mut self.state.items {
            if i.places.networks.contains(id) {
                i.places = i.places.without(id);
                touched = true;
            }
        }
        let p = &mut self.places;
        p.store.data.networks.retain(|n| &n.id != id);
        if let Some(last) = &mut p.store.data.last_confirmed {
            last.remove(id);
        }
        p.here
            .last_confirmed
            .clone_from(&p.store.data.last_confirmed);
        self.save_places()?;
        self.refresh_matches();
        if touched {
            self.persist()?;
        }
        info!(network = %id, "network forgotten");
        Ok(Reply::Done)
    }

    /// Export: with a password, every saved network sealed under it;
    /// without, none, and items that used networks need them again.
    pub(super) fn export_networks(
        &self,
        password: Option<&str>,
        items: &mut [BlockItem],
    ) -> Result<Option<SealedNetworks>, (ErrorCode, String)> {
        let Some(pw) = password else {
            for i in items {
                if !i.places.is_anywhere() {
                    i.places.networks.clear();
                    i.places.needs_networks = i.places.mode != PlaceMode::Anywhere;
                }
            }
            return Ok(None);
        };
        if pw.chars().count() < MIN_BACKUP_PASSWORD_CHARS {
            return Err(bad(format!(
                "a backup password needs at least {MIN_BACKUP_PASSWORD_CHARS} characters"
            )));
        }
        let plain = sealed_payload(&self.places.store.data.networks).map_err(internal)?;
        seal_with_password(pw, &plain).map(Some).map_err(internal)
    }

    /// Import a backup's networks before anything else is changed: a
    /// missing or wrong password fails here and nothing is imported.
    /// Networks are only ever added (existing ones are never changed), and
    /// the backup's items are pointed at the ids they got here.
    pub(super) fn import_networks(
        &mut self,
        backup: &mut Backup,
        password: Option<&str>,
        skip: bool,
    ) -> Result<Vec<String>, (ErrorCode, String)> {
        if backup.format != stillwater_proto::BACKUP_FORMAT
            || backup.version > stillwater_proto::BACKUP_VERSION
        {
            return Err(bad("not a Stillwater backup this version can read"));
        }
        let mut notes = Vec::new();
        let mut map: BTreeMap<NetworkId, NetworkId> = BTreeMap::new();
        if let Some(sealed) = backup.networks.take() {
            if skip {
                notes.push(
                    "saved networks: left out; rules that used them need networks picked again"
                        .into(),
                );
            } else {
                let pw = password.ok_or_else(|| {
                    bad("this backup holds saved networks protected by a password: give the backup password, or import without networks")
                })?;
                let plain = open_with_password(&sealed, pw).map_err(|e| match e {
                    OpenError::Wrong => (
                        ErrorCode::WrongProof,
                        "wrong backup password; nothing was imported".to_owned(),
                    ),
                    OpenError::Bad(m) => bad(format!("{m}; nothing was imported")),
                })?;
                let nets: Vec<SavedNetwork> = serde_json::from_slice(&plain).map_err(|e| {
                    bad(format!(
                        "damaged networks in the backup ({e}); nothing was imported"
                    ))
                })?;
                if let Some(e) = nets.iter().find_map(|n| n.validate().err()) {
                    return Err(bad(format!(
                        "a network in the backup is invalid ({e}); nothing was imported"
                    )));
                }
                let mut added: Vec<SavedNetwork> = Vec::new();
                for n in nets {
                    let store = &self.places.store;
                    let same = store.data.networks.iter().find(|s| s.same_place(&n));
                    let same = same.or_else(|| added.iter().find(|s| s.same_place(&n)));
                    if let Some(s) = same {
                        map.insert(n.id.clone(), s.id.clone());
                        continue;
                    }
                    let id = if store.get(&n.id).is_some() || added.iter().any(|a| a.id == n.id) {
                        store.new_id()
                    } else {
                        n.id.clone()
                    };
                    map.insert(n.id.clone(), id.clone());
                    added.push(SavedNetwork { id, ..n });
                }
                if self.places.store.data.networks.len() + added.len() > MAX_NETWORKS {
                    return Err(bad(format!(
                        "the backup would take saved networks over {MAX_NETWORKS}; nothing was imported"
                    )));
                }
                let (n_added, n_known) = (added.len(), map.len() - added.len());
                self.places.store.data.networks.extend(added);
                self.save_places()?;
                self.refresh_matches();
                notes.push(format!(
                    "saved networks: {n_added} added, {n_known} already saved"
                ));
            }
        }
        // Point items at the ids here; anything unknown is dropped, and an
        // item left without networks needs them again (in force anywhere).
        for i in &mut backup.items {
            let old = std::mem::take(&mut i.places.networks);
            for n in old {
                if let Some(t) = map.get(&n) {
                    i.places.networks.insert(t.clone());
                }
            }
            if i.places.networks.is_empty() && i.places.mode != PlaceMode::Anywhere {
                i.places.needs_networks = true;
            }
        }
        Ok(notes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::Backends;
    use crate::store::Store;
    use jiff::tz::TimeZone;
    use stillwater_core::engine::PresetLibrary;
    use stillwater_core::item::ItemId;
    use stillwater_core::lock::{Lock, LockKind};
    use stillwater_core::place::{PlaceReason, Places};
    use stillwater_core::{ItemStatus, WebPattern};
    use stillwater_proto::{Request as R, Response};
    use stillwater_sys::clock::FakeClock;
    use stillwater_sys::hosts::FakeHosts;
    use stillwater_sys::netid::{FakeNetwork, Subnet};
    use stillwater_sys::procs::FakeProcs;

    const T0: i64 = 1_800_000_000;

    struct Rig {
        d: Daemon,
        net: FakeNetwork,
        secs: i64,
        dir: tempfile::TempDir,
    }

    fn clock(secs: i64) -> FakeClock {
        FakeClock {
            wall: Timestamp::from_second(T0 + secs).unwrap_or(Timestamp::UNIX_EPOCH),
            boot: SignedDuration::from_secs(100 + secs),
            synced: false,
        }
    }

    fn daemon(dir: &std::path::Path, net: &FakeNetwork) -> Daemon {
        let backends = Backends {
            hosts: Box::new(FakeHosts {
                content: String::new(),
                writes: 0,
            }),
            procs: Box::new(FakeProcs::default()),
            clock: Box::new(clock(0)),
            notifier: Box::new(stillwater_sys::notify::LogNotifier::default()),
            sysconf: None,
            net: Box::new(net.clone()),
        };
        let mut d = Daemon::new(
            Store {
                dir: dir.to_owned(),
            },
            PresetLibrary::new(),
            1000,
            backends,
        )
        .unwrap_or_else(|e| unreachable!("{e}"));
        d.tz = TimeZone::UTC;
        d
    }

    impl Rig {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
            std::fs::create_dir_all(dir.path().join("secrets")).ok();
            let net = FakeNetwork::default();
            Self {
                d: daemon(dir.path(), &net),
                net,
                secs: 0,
                dir,
            }
        }

        fn advance(&mut self, secs: i64) {
            self.secs += secs;
            self.d.backends.clock = Box::new(clock(self.secs));
            self.d.tick();
        }

        fn ok(&mut self, r: R) -> Reply {
            match self.d.handle(r) {
                Response::Ok { reply } => reply,
                Response::Error { code, message } => {
                    unreachable!("expected ok, got {code:?}: {message}")
                }
            }
        }

        fn err(&mut self, r: R) -> ErrorCode {
            match self.d.handle(r) {
                Response::Ok { reply } => unreachable!("expected an error, got {reply:?}"),
                Response::Error { code, .. } => code,
            }
        }

        fn status(&mut self, id: ItemId) -> ItemStatus {
            match self.ok(R::GetItem { id }) {
                Reply::Item(v) => v.status,
                r => unreachable!("{r:?}"),
            }
        }

        fn view(&mut self, id: ItemId) -> stillwater_proto::ItemView {
            match self.ok(R::GetItem { id }) {
                Reply::Item(v) => v,
                r => unreachable!("{r:?}"),
            }
        }

        fn on(&self, links: Option<Vec<Link>>) {
            self.net.set(|n| n.links = links);
        }

        fn save(&mut self, key: &str, label: &str) -> NetworkId {
            match self.ok(R::SaveNetwork {
                key: key.into(),
                label: label.into(),
                add_to: None,
            }) {
                Reply::NetworkSaved { network } => network.id,
                r => unreachable!("{r:?}"),
            }
        }

        fn create(&mut self, item: BlockItem) -> ItemId {
            match self.ok(R::CreateItem { item }) {
                Reply::Created { id } => id,
                r => unreachable!("{r:?}"),
            }
        }
    }

    fn wifi(ssid: &str, bssid: &str) -> Link {
        Link::Wifi {
            device: "wlan0".into(),
            ssid: ssid.into(),
            bssid: bssid.into(),
        }
    }

    fn ap(ssid: &str, bssid: &str, active: bool) -> WifiAp {
        WifiAp {
            ssid: ssid.into(),
            bssid: bssid.into(),
            signal: 60,
            active,
            device: "wlan0".into(),
        }
    }

    fn wired(mac: Option<&str>) -> Link {
        Link::Wired {
            device: "eth0".into(),
            gateway: std::net::Ipv4Addr::new(10, 0, 0, 1),
            gateway_mac: mac.map(str::to_owned),
            subnet: "10.0.0.0/24".parse::<Subnet>().ok(),
        }
    }

    const HOME_AP: &str = "aa:aa:aa:aa:aa:01";
    const HOME_AP2: &str = "aa:aa:aa:aa:aa:02";
    const FAKE_AP: &str = "ee:ee:ee:ee:ee:ee";

    fn key(ssid: &str) -> String {
        format!("wifi:{}", hex(ssid))
    }

    fn rule(name: &str, mode: PlaceMode, nets: &[&NetworkId], lock: bool) -> BlockItem {
        let mut i = BlockItem::new(ItemId(0), name);
        i.web
            .block
            .insert(WebPattern::parse("reddit.com").unwrap_or_else(|e| unreachable!("{e}")));
        i.places = Places {
            mode,
            networks: nets.iter().map(|n| (*n).clone()).collect(),
            needs_networks: false,
            hold_offline: false,
        };
        if lock {
            i.lock = Some(Lock::new(LockKind::Friend).unwrap_or_else(|e| unreachable!("{e}")));
        }
        i
    }

    /// Home Wi-Fi saved while connected; work wired saved.
    fn setup(r: &mut Rig) -> (NetworkId, NetworkId) {
        r.on(Some(vec![wifi("Home", HOME_AP)]));
        r.net.set(|n| {
            n.aps = vec![
                ap("Home", HOME_AP, true),
                ap("Cafe", "cc:cc:cc:cc:cc:01", false),
            ];
        });
        let home = r.save(&key("Home"), "Home");
        r.on(Some(vec![wired(Some("02:00:00:00:00:01"))]));
        r.net.set(|n| n.aps.clear());
        let work = r.save("wired:eth0", "Office");
        (home, work)
    }

    #[test]
    fn identify_needs_ssid_and_bssid() {
        let saved = vec![SavedNetwork {
            id: NetworkId("net-1".into()),
            label: "Home".into(),
            kind: SavedKind::Wifi {
                ssid: "Home".into(),
                bssids: [HOME_AP.to_owned()].into(),
            },
            saved_at: Timestamp::UNIX_EPOCH,
        }];
        let (m, c, _) = identify(&saved, &[wifi("Home", HOME_AP)]);
        assert!(c && m.contains(&NetworkId("net-1".into())));
        // A hotspot renamed to the same SSID: not a match, not confirmed.
        let (m, c, per) = identify(&saved, &[wifi("Home", FAKE_AP)]);
        assert!(!c && m.is_empty());
        assert_eq!(per, vec![LinkMatch::Ambiguous(NetworkId("net-1".into()))]);
        // Another network: confirmed, nothing matched.
        let (m, c, _) = identify(&saved, &[wifi("Cafe", FAKE_AP)]);
        assert!(c && m.is_empty());
        // Disconnected, or a gateway without a MAC: not confirmed.
        assert!(!identify(&saved, &[]).1);
        assert!(!identify(&saved, &[wired(None)]).1);
    }

    #[test]
    fn list_and_save_networks() {
        let mut r = Rig::new();
        r.on(Some(vec![
            wifi("Home", HOME_AP),
            wired(Some("02:00:00:00:00:01")),
        ]));
        r.net.set(|n| {
            n.aps = vec![
                ap("Home", HOME_AP, true),
                ap("Home", HOME_AP2, false),
                ap("Cafe", "cc:cc:cc:cc:cc:01", false),
            ];
        });
        let Reply::Networks(v) = r.ok(R::ListNetworks {
            rescan: true,
            saved_only: false,
        }) else {
            unreachable!()
        };
        assert_eq!(v.current.len(), 2);
        assert_eq!(
            v.current[0].bssids,
            vec![HOME_AP.to_owned(), HOME_AP2.to_owned()]
        );
        assert_eq!(v.current[1].subnet.as_deref(), Some("10.0.0.0/24"));
        assert_eq!(v.nearby.len(), 1);
        assert_eq!(v.nearby[0].name, "Cafe");
        assert_eq!(v.saved, Vec::new());
        let home = r.save(&key("Home"), "Home");
        // Saving again gives the same network.
        assert_eq!(r.save(&key("Home"), "Home again"), home);
        assert_eq!(
            r.err(R::SaveNetwork {
                key: "wifi:00".into(),
                label: "x".into(),
                add_to: None
            }),
            ErrorCode::BadRequest
        );
        assert_eq!(
            r.err(R::SaveNetwork {
                key: key("Cafe"),
                label: String::new(),
                add_to: None
            }),
            ErrorCode::BadRequest
        );
        let Reply::Networks(v) = r.ok(R::ListNetworks {
            rescan: true,
            saved_only: false,
        }) else {
            unreachable!()
        };
        assert_eq!(v.saved.len(), 1);
        assert!(v.saved[0].here);
        assert_eq!(v.current[0].saved_as.as_ref(), Some(&home));
        // Nothing sensitive in the clear on disk; never a password.
        let state = std::fs::read_to_string(r.dir.path().join("state.json")).unwrap_or_default();
        assert!(!state.contains(HOME_AP));
        let raw = std::fs::read(r.dir.path().join("networks.enc")).unwrap_or_default();
        assert!(!String::from_utf8_lossy(&raw).contains("Home"));
    }

    #[test]
    fn only_and_except_follow_the_network() {
        let mut r = Rig::new();
        let (home, work) = setup(&mut r);
        let only_work = r.create(rule("work", PlaceMode::Only, &[&work], false));
        let not_home = r.create(rule("not home", PlaceMode::Except, &[&home], false));
        // At work (wired).
        r.advance(1);
        assert!(r.status(only_work).is_blocking());
        assert!(r.status(not_home).is_blocking());
        let v = r.view(only_work);
        let p = v.places.unwrap_or_else(|| unreachable!());
        assert_eq!(p.reason, PlaceReason::OnListed);
        assert_eq!(p.networks[0].label, "Office");
        // At home.
        r.on(Some(vec![wifi("Home", HOME_AP)]));
        r.advance(1);
        assert_eq!(r.status(only_work), ItemStatus::Elsewhere);
        assert_eq!(r.status(not_home), ItemStatus::Elsewhere);
        // A hotspot pretending to be home: except-rule back in force.
        r.on(Some(vec![wifi("Home", FAKE_AP)]));
        r.advance(1);
        assert!(r.status(not_home).is_blocking());
        // Detection fails: except-rule in force.
        r.on(None);
        r.advance(1);
        assert!(r.status(not_home).is_blocking());
        let Reply::Status(s) = r.ok(R::Status) else {
            unreachable!()
        };
        assert!(!s.network.confirmed);
        assert!(s.network.error.is_some());
    }

    #[test]
    fn wifi_off_ends_it_unless_hardcore() {
        let mut r = Rig::new();
        let (_home, work) = setup(&mut r);
        let soft = r.create(rule("soft", PlaceMode::Only, &[&work], true));
        let mut hard = rule("work", PlaceMode::Only, &[&work], true);
        hard.places.hold_offline = true;
        let id = r.create(hard);
        r.advance(1);
        assert!(r.status(soft).is_blocking());
        r.on(Some(vec![]));
        r.advance(1);
        // By default, disconnecting ends it (even locked).
        assert_eq!(r.status(soft), ItemStatus::Elsewhere);
        // Back at the office; the hardcore one from here.
        r.on(Some(vec![wired(Some("02:00:00:00:00:01"))]));
        r.advance(1);
        assert!(r.status(soft).is_blocking());
        r.advance(1);
        assert!(r.status(id).is_blocking());
        // Cable out: disconnected. Held while locked.
        r.on(Some(vec![]));
        r.advance(1);
        assert!(r.status(id).is_blocking());
        assert_eq!(
            r.view(id).places.map(|p| p.reason),
            Some(PlaceReason::HeldLastNetwork)
        );
        // Survives a daemon restart.
        let mut d2 = daemon(r.dir.path(), &r.net);
        d2.tick();
        let now = d2.now();
        assert!(d2.evaluation(now).status[&id].is_blocking());
        // A different, confirmed network releases it.
        r.on(Some(vec![wifi("Cafe", "cc:cc:cc:cc:cc:01")]));
        r.advance(1);
        assert_eq!(r.status(id), ItemStatus::Elsewhere);
        // And going offline after that does not bring it back.
        r.on(Some(vec![]));
        r.advance(1);
        assert_eq!(r.status(id), ItemStatus::Elsewhere);
    }

    #[test]
    fn locked_places_only_tighten() {
        let mut r = Rig::new();
        let (home, work) = setup(&mut r);
        let id = r.create(rule("x", PlaceMode::Only, &[&work], true));
        let mut item = r.view(id).item;
        // More networks: allowed.
        item.places.networks.insert(home.clone());
        r.ok(R::UpdateItem { item: item.clone() });
        // Fewer: refused.
        let mut fewer = item.clone();
        fewer.places.networks.remove(&home);
        assert_eq!(r.err(R::UpdateItem { item: fewer }), ErrorCode::Locked);
        // Forgetting a network a locked "only" item lists: refused.
        assert_eq!(
            r.err(R::ForgetNetwork { id: home.clone() }),
            ErrorCode::Locked
        );
        // Anywhere: allowed (strictest).
        let mut any = item.clone();
        any.places = Places::default();
        r.ok(R::UpdateItem { item: any.clone() });
        // And back to "only": refused.
        assert_eq!(r.err(R::UpdateItem { item }), ErrorCode::Locked);
        // An "except" lock: removing networks is fine, adding is not.
        let e = r.create(rule("e", PlaceMode::Except, &[&home, &work], true));
        let mut ei = r.view(e).item;
        ei.places.networks.remove(&work);
        r.ok(R::UpdateItem { item: ei.clone() });
        ei.places.networks.insert(work.clone());
        assert_eq!(r.err(R::UpdateItem { item: ei }), ErrorCode::Locked);
        // Forgetting an excepted network tightens: allowed, and the item
        // then needs networks (in force everywhere).
        r.ok(R::ForgetNetwork { id: home.clone() });
        let v = r.view(e);
        assert!(v.item.places.needs_networks);
        assert_eq!(v.places.map(|p| p.reason), Some(PlaceReason::NeedsNetworks));
        // Unknown ids are refused.
        let mut bad_item = rule("b", PlaceMode::Only, &[&home], false);
        bad_item.name = "b".into();
        assert_eq!(
            r.err(R::CreateItem { item: bad_item }),
            ErrorCode::BadRequest
        );
    }

    #[test]
    fn adding_access_points_respects_except_locks() {
        let mut r = Rig::new();
        let (home, _) = setup(&mut r);
        r.on(Some(vec![wifi("Home", HOME_AP2)]));
        r.net.set(|n| n.aps = vec![ap("Home", HOME_AP2, true)]);
        r.advance(1);
        let add = |to: &NetworkId| R::SaveNetwork {
            key: key("Home"),
            label: String::new(),
            add_to: Some(to.clone()),
        };
        let e = r.create(rule("e", PlaceMode::Except, &[&home], true));
        assert_eq!(r.err(add(&home)), ErrorCode::Locked);
        // Unlocked: fine, and the access point is recognised.
        r.d.state.items.retain(|i| i.id != e);
        let Reply::NetworkSaved { network } = r.ok(add(&home)) else {
            unreachable!()
        };
        assert_eq!(network.bssids.len(), 2);
        assert!(network.here);
    }

    #[test]
    fn backups_with_and_without_a_password() {
        let mut r = Rig::new();
        let (home, work) = setup(&mut r);
        r.create(rule("work", PlaceMode::Only, &[&work], true));
        r.create(rule("not home", PlaceMode::Except, &[&home], false));
        // Short password refused.
        assert_eq!(
            r.err(R::Export {
                password: Some("short".into())
            }),
            ErrorCode::BadRequest
        );
        let Reply::Backup { backup: plain } = r.ok(R::Export { password: None }) else {
            unreachable!()
        };
        assert!(plain.networks.is_none());
        let json = serde_json::to_string(&plain).unwrap_or_default();
        assert!(!json.contains(HOME_AP) && !json.contains("02:00:00:00:00:01"));
        assert!(
            plain
                .items
                .iter()
                .all(|i| i.places.needs_networks && i.places.networks.is_empty())
        );
        let Reply::Backup { backup: sealed } = r.ok(R::Export {
            password: Some("backup password".into()),
        }) else {
            unreachable!()
        };
        let json = serde_json::to_string(&sealed).unwrap_or_default();
        assert!(!json.contains(HOME_AP) && !json.contains("02:00:00:00:00:01"));

        // A fresh computer.
        let mut fresh = Rig::new();
        let import = |b: &Backup, pw: Option<&str>, skip: bool| R::Import {
            backup: b.clone(),
            replace: false,
            password: pw.map(str::to_owned),
            skip_networks: skip,
        };
        // No password, wrong password: nothing imported.
        assert_eq!(
            fresh.err(import(&sealed, None, false)),
            ErrorCode::BadRequest
        );
        assert_eq!(
            fresh.err(import(&sealed, Some("not the password"), false)),
            ErrorCode::WrongProof
        );
        assert_eq!(fresh.d.state.items, Vec::new());
        assert_eq!(fresh.d.places.store.data.networks, Vec::new());
        // The right password: networks and rules come back intact.
        let Reply::Imported { created, .. } =
            fresh.ok(import(&sealed, Some("backup password"), false))
        else {
            unreachable!()
        };
        assert_eq!(created.len(), 2);
        assert_eq!(fresh.d.places.store.data.networks.len(), 2);
        let w = fresh.view(created[0]);
        assert_eq!(w.item.places.mode, PlaceMode::Only);
        assert!(!w.item.places.needs_networks);
        assert_eq!(
            w.places.map(|p| p.networks[0].label.clone()),
            Some("Office".into())
        );
        // Importing again maps onto the same networks (no duplicates).
        fresh.ok(import(&sealed, Some("backup password"), false));
        assert_eq!(fresh.d.places.store.data.networks.len(), 2);

        // Without networks: modes kept, networks to be picked, in force.
        let mut other = Rig::new();
        let Reply::Imported { created, .. } = other.ok(import(&plain, None, false)) else {
            unreachable!()
        };
        other.on(Some(vec![wifi("Home", HOME_AP)]));
        other.advance(1);
        for id in created {
            let v = other.view(id);
            assert!(v.item.places.needs_networks);
            assert_ne!(v.item.places.mode, PlaceMode::Anywhere);
            assert!(v.status.is_blocking());
        }
        // Skipping a sealed backup's networks works the same way.
        let Reply::Imported {
            created, skipped, ..
        } = other.ok(import(&sealed, None, true))
        else {
            unreachable!()
        };
        assert!(skipped.iter().any(|s| s.contains("saved networks")));
        assert!(
            created
                .iter()
                .all(|id| other.view(*id).item.places.needs_networks)
        );
    }

    #[test]
    fn lost_network_file_makes_rules_strict() {
        let mut r = Rig::new();
        let (_, work) = setup(&mut r);
        let id = r.create(rule("work", PlaceMode::Only, &[&work], false));
        std::fs::remove_file(r.dir.path().join("secrets/networks.key")).ok();
        let mut d2 = daemon(r.dir.path(), &r.net);
        d2.tick();
        let item = d2.state.item(id).cloned().unwrap_or_else(|| unreachable!());
        assert!(item.places.needs_networks && item.places.networks.is_empty());
        let now = d2.now();
        assert!(d2.evaluation(now).status[&id].is_blocking());
    }

    #[test]
    fn detection_only_runs_when_needed() {
        let mut r = Rig::new();
        r.on(Some(vec![wifi("Home", HOME_AP)]));
        r.advance(1);
        r.advance(1);
        assert_eq!(r.net.calls(), 0, "no item uses places: never probed");
        let (home, _) = setup(&mut r);
        r.create(rule("e", PlaceMode::Except, &[&home], false));
        let before = r.net.calls();
        r.advance(1);
        r.advance(1);
        r.advance(1);
        // One check, then nothing until the fingerprint changes or 15 s pass.
        assert_eq!(r.net.calls(), before + 1);
        r.on(Some(vec![wifi("Home", HOME_AP)]));
        r.advance(1);
        assert_eq!(r.net.calls(), before + 2);
        r.advance(15);
        assert_eq!(r.net.calls(), before + 3);
    }
}
