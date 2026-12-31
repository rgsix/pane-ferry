use paneferry_transport::DesktopWindowInfo;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

pub const CLOSE_COOLDOWN_MS: u64 = 5_000;
const REAPPEAR_ABSENCE_MS: u64 = 1_500;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Off,
    SameApp,
    All,
    Selected,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub mode: Mode,
    #[serde(default)]
    pub applications: Vec<String>,
}
impl Rule {
    /// Bind only the in-memory planner rule to its owner. The preference on
    /// disk already stores the application key outside the rule.
    pub fn same_app(owner: &str) -> Self {
        Self {
            mode: Mode::SameApp,
            applications: vec![owner.to_owned()],
        }
    }
    pub fn validate(&self) -> Result<(), String> {
        if self.applications.len() > 128
            || self
                .applications
                .iter()
                .any(|id| paneferry_transport::validate_id(id).is_err())
        {
            return Err("自动接入应用名单无效。".into());
        }
        Ok(())
    }
    fn matches(&self, window: &DesktopWindowInfo) -> bool {
        window.auto_connectable
            && match self.mode {
                Mode::Off => false,
                Mode::All => true,
                Mode::SameApp | Mode::Selected => window
                    .application_key
                    .as_ref()
                    .is_some_and(|id| self.applications.contains(id)),
            }
    }
}

#[derive(Clone)]
struct Pending {
    request_id: String,
    retry_at: u64,
    background: bool,
}

/// One planner per paired device. All connected applications contribute rules
/// to the same union; no initiating-application inference is involved.
#[derive(Default)]
pub struct Planner {
    pub armed: bool,
    seen: HashSet<String>,
    focused_last: HashSet<String>,
    missing_since: HashMap<String, u64>,
    pending: HashMap<String, Pending>,
    closed: HashMap<String, u64>,
    closed_sessions: HashMap<String, u64>,
    takeover: bool,
    import_existing: bool,
    dismissed: HashSet<String>,
}
impl Planner {
    pub fn set_takeover(&mut self, enabled: bool) {
        if enabled == self.takeover {
            return;
        }
        self.takeover = enabled;
        self.import_existing = enabled;
        self.pending.clear();
        // A device takeover deliberately includes the first inventory. Turning
        // it off keeps the seen boundary for application-scoped rules.
        if enabled {
            // A new explicit takeover is a new request to import every window,
            // including receivers closed during an earlier takeover. Repeated
            // enabled ticks must not reset the close cooldown or dismissals.
            self.dismissed.clear();
            self.missing_since.clear();
            self.closed.clear();
            self.closed_sessions.clear();
            self.armed = true;
        }
    }
    pub fn background(&self, id: &str) -> bool {
        self.pending.get(id).is_some_and(|p| p.background)
    }
    pub fn disarm(&mut self) {
        self.armed = false;
        self.seen.clear();
        self.focused_last.clear();
        self.missing_since.clear();
        self.pending.clear();
        // Preserve recent dismissals across a rapid disconnect/reconnect.
    }
    pub fn baseline(&mut self, windows: &[DesktopWindowInfo]) {
        self.seen = windows.iter().map(|w| w.id.clone()).collect();
        self.missing_since.clear();
        self.record_focus(windows);
        self.pending.clear();
        self.armed = true;
    }
    fn record_focus(&mut self, windows: &[DesktopWindowInfo]) {
        // A temporarily omitted focused window has not reported losing focus.
        self.focused_last
            .retain(|id| self.missing_since.contains_key(id));
        self.focused_last
            .extend(windows.iter().filter(|w| w.focused).map(|w| w.id.clone()));
    }
    pub fn dismiss(&mut self, windows: &[String], session: &str, now: u64) {
        // Closing a receiver does not take focus away from its remote window.
        for id in windows {
            self.pending.remove(id);
            self.seen.insert(id.clone());
            self.dismissed.insert(id.clone());
            self.closed.insert(id.clone(), now + CLOSE_COOLDOWN_MS);
        }
        self.closed_sessions
            .insert(session.into(), now + CLOSE_COOLDOWN_MS);
    }
    fn in_cooldown(&self, window: &DesktopWindowInfo) -> bool {
        self.closed.contains_key(&window.id)
            || window
                .session_id
                .as_ref()
                .is_some_and(|s| self.closed_sessions.contains_key(s))
    }
    fn forget_missing(&mut self, present: &HashSet<&str>, now: u64) {
        // Only a second (or later) valid absence can confirm a remap. A
        // present window always cancels the timer, even after a long pause.
        self.missing_since.retain(|id, since| {
            if present.contains(id.as_str()) {
                return false;
            }
            if now.saturating_sub(*since) < REAPPEAR_ABSENCE_MS {
                return true;
            }
            self.seen.remove(id);
            self.dismissed.remove(id);
            self.focused_last.remove(id);
            false
        });
        // A dismissal can outlive the baseline that first saw it.
        for id in self.seen.union(&self.dismissed) {
            if !present.contains(id.as_str()) {
                self.missing_since.entry(id.clone()).or_insert(now);
            }
        }
    }
    pub fn observe(&mut self, windows: &[DesktopWindowInfo], rules: &[Rule], now: u64) {
        self.closed.retain(|_, until| *until > now);
        self.closed_sessions.retain(|_, until| *until > now);
        if !self.armed {
            self.baseline(windows);
            return;
        }
        let present: HashSet<_> = windows.iter().map(|w| w.id.as_str()).collect();
        self.forget_missing(&present, now);
        self.pending.retain(|id, _| present.contains(id.as_str()));
        for window in windows {
            let fresh = self.seen.insert(window.id.clone());
            let blocked = window.controlled || self.in_cooldown(window);
            let activated = !blocked
                && window.focused
                && !window.minimized
                && !self.focused_last.contains(&window.id);
            if blocked || (!activated && self.dismissed.contains(&window.id)) {
                self.pending.remove(&window.id);
            } else if (fresh || self.import_existing || activated)
                && (!window.minimized || self.takeover)
                && rules.iter().any(|r| r.matches(window))
            {
                self.dismissed.remove(&window.id);
                // Refocusing a pending window must preserve its idempotent retry.
                self.pending
                    .entry(window.id.clone())
                    .or_insert_with(|| Pending {
                        request_id: uuid::Uuid::new_v4().to_string(),
                        retry_at: now,
                        background: self.import_existing,
                    });
            }
        }
        // Consume even blocked transitions so cooldown expiry cannot replay one.
        self.record_focus(windows);
        self.import_existing = false;
    }
    pub fn candidate(
        &self,
        windows: &[DesktopWindowInfo],
        rules: &[Rule],
        manual_targets: impl Iterator<Item = String>,
        now: u64,
    ) -> Option<(DesktopWindowInfo, String)> {
        let manual: HashSet<_> = manual_targets.collect();
        windows.iter().find_map(|w| {
            let pending = self.pending.get(&w.id)?;
            if pending.retry_at > now
                || w.controlled
                || w.minimized && !self.takeover
                || self.dismissed.contains(&w.id)
                || self.in_cooldown(w)
                || manual.contains(&w.id)
                || w.app_id.as_ref().is_some_and(|id| manual.contains(id))
                || w.session_id.as_ref().is_some_and(|id| manual.contains(id))
                || !rules.iter().any(|r| r.matches(w))
            {
                return None;
            }
            Some((w.clone(), pending.request_id.clone()))
        })
    }
    pub fn finish(&mut self, id: &str, retry: bool, now: u64) {
        if retry {
            if let Some(pending) = self.pending.get_mut(id) {
                pending.retry_at = now + 5_000;
            }
        } else {
            self.pending.remove(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::slice::from_ref;
    fn window(id: &str, app: &str) -> DesktopWindowInfo {
        serde_json::from_value(
            serde_json::json!({"id":id,"app_id":app,"application_key":app,
            "auto_connectable":true,"window_id":1,"name":app,"title":"fixture",
            "icon_png":null,"minimized":false,"controlled":false}),
        )
        .unwrap()
    }
    fn all() -> Rule {
        Rule {
            mode: Mode::All,
            applications: vec![],
        }
    }
    fn selected(app: &str) -> Rule {
        Rule {
            mode: Mode::Selected,
            applications: vec![app.into()],
        }
    }
    fn next(
        p: &Planner,
        w: &[DesktopWindowInfo],
        r: &[Rule],
        now: u64,
    ) -> Option<(DesktopWindowInfo, String)> {
        p.candidate(w, r, std::iter::empty(), now)
    }
    #[test]
    fn existing_preview_requires_a_new_focus_transition_after_baseline() {
        let rules = [Rule::same_app("feishu")];
        for initially_focused in [false, true] {
            let mut p = Planner::default();
            let mut preview = window("preview", "feishu");
            preview.focused = initially_focused;
            p.observe(from_ref(&preview), &rules, 0);
            p.observe(from_ref(&preview), &rules, 1);
            assert!(next(&p, from_ref(&preview), &rules, 1).is_none());

            preview.focused = false;
            p.observe(from_ref(&preview), &rules, 2);
            preview.focused = true;
            p.observe(from_ref(&preview), &rules, 3);
            let (candidate, _) = next(&p, from_ref(&preview), &rules, 3).unwrap();
            assert_eq!(candidate.id, preview.id);
            assert!(!p.background(&preview.id));
            p.finish(&preview.id, false, 3);
            p.observe(from_ref(&preview), &rules, 4);
            assert!(next(&p, from_ref(&preview), &rules, 4).is_none());
        }
    }
    #[test]
    fn closing_a_focused_preview_waits_for_refocus_even_after_cooldown() {
        let mut p = Planner::default();
        let rules = [Rule::same_app("feishu")];
        let mut preview = window("preview", "feishu");
        preview.session_id = Some("session".into());
        preview.focused = true;
        preview.controlled = true;
        p.baseline(from_ref(&preview));
        p.dismiss(from_ref(&preview.id), "session", 0);
        preview.controlled = false;
        for now in [1, CLOSE_COOLDOWN_MS, 10_000] {
            p.observe(from_ref(&preview), &rules, now);
            assert!(next(&p, from_ref(&preview), &rules, now).is_none());
        }
        preview.focused = false;
        p.observe(from_ref(&preview), &rules, 11_000);
        preview.focused = true;
        p.observe(from_ref(&preview), &rules, 12_000);
        assert!(next(&p, from_ref(&preview), &rules, 12_000).is_some());
        assert!(!p.dismissed.contains(&preview.id));
    }
    #[test]
    fn a_focus_transition_during_window_or_session_cooldown_is_not_deferred() {
        let rules = [Rule::same_app("feishu")];
        for (id, session) in [("preview", "new-session"), ("other", "session")] {
            let mut p = Planner::default();
            let mut preview = window(id, "feishu");
            preview.session_id = Some(session.into());
            p.baseline(from_ref(&preview));
            p.dismiss(&["preview".into()], "session", 0);
            preview.focused = true;
            for now in [CLOSE_COOLDOWN_MS - 1, CLOSE_COOLDOWN_MS] {
                p.observe(from_ref(&preview), &rules, now);
                assert!(next(&p, from_ref(&preview), &rules, now).is_none());
            }
            preview.focused = false;
            p.observe(from_ref(&preview), &rules, 6_000);
            preview.focused = true;
            p.observe(from_ref(&preview), &rules, 7_000);
            assert!(next(&p, from_ref(&preview), &rules, 7_000).is_some());
        }
    }
    #[test]
    fn a_single_omission_or_brief_absence_never_replays_a_known_window_or_its_focus() {
        let rules = [Rule::same_app("feishu")];
        for (dismissed, focused) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut windows = [window("preview", "feishu")];
            windows[0].focused = focused;
            let mut p = Planner::default();
            p.baseline(&windows);
            if dismissed {
                p.dismiss(from_ref(&windows[0].id), "session", 0);
            }
            // One missing scan followed by a slow response is insufficient.
            p.observe(&[], &rules, 6_000);
            p.observe(&windows, &rules, 9_000);
            assert!(next(&p, &windows, &rules, 9_000).is_none());
            assert!(p.missing_since.is_empty());
            // Several fast scans must still respect the elapsed-time threshold.
            for elapsed in [0, 250, 500, 750, 1_000, 1_250, REAPPEAR_ABSENCE_MS - 1] {
                p.observe(&[], &rules, 10_000 + elapsed);
                assert!(p.seen.contains("preview"));
                assert_eq!(p.dismissed.contains("preview"), dismissed);
            }
            p.observe(&windows, &rules, 11_500);
            assert!(next(&p, &windows, &rules, 11_500).is_none());
            assert_eq!(p.dismissed.contains("preview"), dismissed);
            assert!(p.missing_since.is_empty());
        }
    }
    #[test]
    fn two_missing_scans_spanning_the_threshold_allow_a_same_id_remap_without_focus() {
        let rules = [Rule::same_app("feishu")];
        let windows = [window("preview", "feishu")];
        for dismissed in [false, true] {
            let mut p = Planner::default();
            p.baseline(&windows);
            if dismissed {
                p.dismiss(from_ref(&windows[0].id), "session", 0);
            }
            p.observe(&[], &rules, 6_000);
            assert!(p.seen.contains("preview"));
            assert_eq!(p.dismissed.contains("preview"), dismissed);
            p.observe(&[], &rules, 6_000 + REAPPEAR_ABSENCE_MS);
            assert!(!p.seen.contains("preview"));
            assert!(!p.dismissed.contains("preview"));
            assert!(p.missing_since.is_empty());
            p.observe(&windows, &rules, 8_000);
            assert!(next(&p, &windows, &rules, 8_000).is_some());
        }
    }
    #[test]
    fn disarming_resets_absence_but_remaps_still_respect_close_cooldown() {
        let mut p = Planner::default();
        let mut preview = window("preview", "feishu");
        let rules = [Rule::same_app("feishu")];
        p.baseline(from_ref(&preview));
        p.dismiss(from_ref(&preview.id), "session", 0);
        p.observe(&[], &rules, 1);
        p.disarm();
        assert!(p.missing_since.is_empty());
        p.observe(&[], &rules, 2); // New baseline, only the dismissal persists.
        p.observe(&[], &rules, 2_000);
        assert!(p.dismissed.contains(&preview.id));
        p.observe(&[], &rules, 2_000 + REAPPEAR_ABSENCE_MS);
        assert!(!p.dismissed.contains(&preview.id));
        preview.focused = true;
        for now in [4_000, CLOSE_COOLDOWN_MS] {
            p.observe(from_ref(&preview), &rules, now);
            assert!(next(&p, from_ref(&preview), &rules, now).is_none());
        }
    }
    #[test]
    fn focus_cannot_bypass_window_eligibility_or_clear_an_unmatched_dismissal() {
        let mut p = Planner::default();
        let rules = [Rule::same_app("feishu")];
        let mut windows = [
            window("controlled", "feishu"),
            window("minimized", "feishu"),
            window("popup", "feishu"),
            window("other", "browser"),
        ];
        p.baseline(&windows);
        p.dismiss(from_ref(&windows[3].id), "session", 0);
        windows[0].controlled = true;
        windows[1].minimized = true;
        windows[2].auto_connectable = false;
        for w in &mut windows {
            w.focused = true;
        }
        p.observe(&windows, &rules, 6_000);
        assert!(p.dismissed.contains("other"));
        assert!(p.pending.is_empty());
        windows[0].controlled = false;
        windows[1].minimized = false;
        windows[2].auto_connectable = true;
        p.observe(&windows, &[all()], 7_000);
        assert!(next(&p, &windows, &[all()], 7_000).is_none());
    }
    #[test]
    fn same_app_binds_only_the_owner_key_and_obeys_the_existing_window_boundary() {
        let stored: Rule = serde_json::from_str(r#"{"mode":"same_app"}"#).unwrap();
        stored.validate().unwrap();
        assert_eq!(stored.mode, Mode::SameApp);
        assert!(stored.applications.is_empty());
        let mut p = Planner::default();
        let rules = [Rule::same_app("feishu")];
        let old = window("existing", "feishu");
        p.baseline(from_ref(&old));
        let mut other = window("other", "browser");
        other.app_id = Some("feishu".into());
        let mut legacy = window("legacy", "feishu");
        legacy.application_key = None;
        let mut popup = window("popup", "feishu");
        popup.auto_connectable = false;
        let mut preview = window("preview", "feishu");
        preview.app_id = None;
        let windows = [old, other, legacy, popup, preview];
        p.observe(&windows, &rules, 1);
        let (w, _) = next(&p, &windows, &rules, 1).unwrap();
        assert_eq!(w.id, "preview");
        p.finish(&w.id, false, 1);
        assert!(next(&p, &windows, &rules, 2).is_none());
    }
    #[test]
    fn adding_a_second_app_keeps_the_first_apps_pending_window_only() {
        let mut p = Planner::default();
        let rules = [Rule::same_app("editor"), Rule::same_app("browser")];
        p.baseline(&[]);
        let mut windows = vec![
            window("editor-new", "editor"),
            window("browser-old", "browser"),
        ];
        p.observe(&windows, &rules[..1], 1);
        windows.push(window("browser-new", "browser"));
        p.observe(&windows, &rules, 2);
        for expected in ["editor-new", "browser-new"] {
            let (w, _) = next(&p, &windows, &rules, 2).unwrap();
            assert_eq!(w.id, expected);
            p.finish(&w.id, false, 2);
        }
        assert!(next(&p, &windows, &rules, 3).is_none());
    }
    #[test]
    fn multiple_applications_union_rules_and_connect_each_window_once() {
        let mut p = Planner::default();
        let old = window("old", "editor");
        p.observe(from_ref(&old), &[all(), all()], 0);
        assert!(next(&p, from_ref(&old), &[all()], 0).is_none());
        let windows = [old, window("new", "chooser")];
        let rules = [all(), selected("chooser")];
        p.observe(&windows, &rules, 100);
        let (w, _) = next(&p, &windows, &rules, 100).unwrap();
        assert_eq!(w.id, "new");
        p.finish(&w.id, false, 100);
        p.observe(&windows, &rules, 200);
        assert!(next(&p, &windows, &rules, 200).is_none());
    }
    #[test]
    fn selected_rules_are_a_union_and_do_not_capture_old_unmatched_windows_when_changed() {
        let mut p = Planner::default();
        p.baseline(&[]);
        let windows = [
            window("one", "chooser"),
            window("two", "browser"),
            window("three", "editor"),
        ];
        let rules = [selected("chooser"), selected("browser")];
        p.observe(&windows, &rules, 0);
        for _ in 0..2 {
            let (w, _) = next(&p, &windows, &rules, 0).unwrap();
            assert_ne!(w.id, "three");
            p.finish(&w.id, false, 0);
        }
        p.observe(&windows, &[all()], 100);
        assert!(next(&p, &windows, &[all()], 100).is_none());
    }
    #[test]
    fn explicit_launch_reservation_and_controlled_windows_win_over_automatic_rules() {
        let mut p = Planner::default();
        p.baseline(&[]);
        let mut windows = [window("new", "editor")];
        p.observe(&windows, &[all()], 0);
        assert!(p
            .candidate(&windows, &[all()], ["editor".into()].into_iter(), 0)
            .is_none());
        windows[0].controlled = true;
        p.observe(&windows, &[all()], 1);
        windows[0].controlled = false;
        p.observe(&windows, &[all()], 2);
        assert!(next(&p, &windows, &[all()], 2).is_none());
    }
    #[test]
    fn close_cooldown_survives_rearming_and_does_not_reopen_a_still_existing_window() {
        let mut p = Planner::default();
        p.baseline(&[]);
        let mut w = window("new", "chooser");
        w.session_id = Some("session".into());
        p.observe(from_ref(&w), &[all(), all()], 0);
        p.dismiss(from_ref(&w.id), "session", 100);
        p.disarm();
        p.baseline(&[]);
        p.observe(from_ref(&w), &[all()], 4999);
        assert!(next(&p, from_ref(&w), &[all()], 4999).is_none());
        p.observe(from_ref(&w), &[all()], 9000);
        assert!(next(&p, &[w], &[all()], 9000).is_none());
        let fresh = window("different", "chooser");
        p.observe(from_ref(&fresh), &[all()], 9001);
        assert!(next(&p, &[fresh], &[all()], 9001).is_some());
    }
    #[test]
    fn retry_keeps_request_id_and_legacy_popups_minimized_windows_are_not_opened() {
        let mut p = Planner::default();
        p.baseline(&[]);
        let mut w = window("new", "chooser");
        p.observe(from_ref(&w), &[all()], 0);
        let (_, first) = next(&p, from_ref(&w), &[all()], 0).unwrap();
        p.finish(&w.id, true, 0);
        w.focused = true;
        p.observe(from_ref(&w), &[all()], 1);
        assert!(next(&p, from_ref(&w), &[all()], 4999).is_none());
        assert_eq!(next(&p, &[w], &[all()], 5000).unwrap().1, first);
        let mut unsupported = window("tooltip", "editor");
        unsupported.auto_connectable = false;
        let mut hidden = window("hidden", "editor");
        hidden.minimized = true;
        p.observe(&[unsupported.clone(), hidden.clone()], &[all()], 6000);
        assert!(next(&p, &[unsupported, hidden], &[all()], 6000).is_none());
    }
    #[test]
    fn device_takeover_imports_existing_windows_and_keeps_tracking_without_an_anchor() {
        let mut p = Planner::default();
        let old = window("old", "editor");
        let mut minimized = window("minimized", "browser");
        minimized.minimized = true;
        let mut connected = window("manual", "terminal");
        connected.controlled = true;
        let mut popup = window("popup", "editor");
        popup.auto_connectable = false;
        let mut windows = vec![old, minimized, connected, popup];
        p.baseline(&windows);
        p.set_takeover(true);
        p.observe(&windows, &[all()], 0);
        for expected in ["old", "minimized"] {
            let (w, _) = next(&p, &windows, &[all()], 0).unwrap();
            assert_eq!(w.id, expected);
            assert!(p.background(&w.id));
            p.finish(&w.id, false, 0);
        }
        assert!(next(&p, &windows, &[all()], 0).is_none());
        windows.push(window("new", "unrelated"));
        p.observe(&windows, &[all()], 1);
        let (w, _) = next(&p, &windows, &[all()], 1).unwrap();
        assert_eq!(w.id, "new");
        assert!(!p.background(&w.id));
        p.finish(&w.id, false, 1);
        p.observe(&windows, &[all()], 2);
        assert!(next(&p, &windows, &[all()], 2).is_none());
    }
    #[test]
    fn mode_switch_drops_pending_imports_and_new_takeover_reimports_dismissed_windows() {
        let mut p = Planner::default();
        let windows = [window("dismissed", "chooser"), window("old", "editor")];
        p.baseline(&windows);
        p.dismiss(&["dismissed".into()], "session", 0);
        p.set_takeover(true);
        p.observe(&windows, &[all()], 10_000);
        assert_eq!(
            next(&p, &windows, &[all()], 10_000).unwrap().0.id,
            "dismissed"
        );
        p.set_takeover(false);
        p.observe(&windows, &[all()], 10_001);
        assert!(next(&p, &windows, &[all()], 10_001).is_none());
        p.set_takeover(true);
        p.observe(&windows, &[all()], 20_000);
        assert_eq!(
            next(&p, &windows, &[all()], 20_000).unwrap().0.id,
            "dismissed"
        );
        assert!(p
            .candidate(
                &windows,
                &[all()],
                ["old".into(), "dismissed".into()].into_iter(),
                20_000
            )
            .is_none());
    }
    #[test]
    fn receiver_close_is_respected_until_a_new_explicit_takeover_even_inside_cooldown() {
        let mut p = Planner::default();
        let mut window = window("existing", "editor");
        window.session_id = Some("session".into());
        let windows = [window];
        p.set_takeover(true);
        p.observe(&windows, &[all()], 0);
        assert!(next(&p, &windows, &[all()], 0).is_some());
        p.finish("existing", false, 0);
        p.dismiss(&["existing".into()], "session", 1);
        p.set_takeover(true); // Ordinary polling must not reopen it.
        p.observe(&windows, &[all()], 2);
        assert!(next(&p, &windows, &[all()], 2).is_none());
        p.set_takeover(false);
        p.set_takeover(true); // Explicit user restart supersedes the dismissal.
        p.observe(&windows, &[all()], 3);
        assert_eq!(next(&p, &windows, &[all()], 3).unwrap().0.id, "existing");
    }
}
