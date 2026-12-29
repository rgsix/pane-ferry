use super::*;
use anyhow::Context;
use request::Launch;

impl Client {
    pub(super) fn launch(&mut self, launch: Launch) -> Result<String> {
        let Launch {
            app_id,
            request_id,
            backend,
            attach,
            scale_factor,
            launch_mode: mode,
            window_only,
        } = launch;
        ensure!(
            paneferry_protocol::identifier(&app_id)
                && paneferry_protocol::identifier(&request_id)
                && backend == "native"
                && (1..=2).contains(&scale_factor),
            "invalid_request"
        );
        if attach {
            ensure!(self.video && self.session.is_none(), "invalid_request");
        }
        let isolated = mode == LaunchMode::Isolated;
        let (listed, ticket) = {
            let mut s = self.state.lock().unwrap();
            ensure!(s.sharing, "sharing_disabled");
            s.maintain_isolation(self.system.as_mut(), Instant::now());
            if let Some(id) = prior_request(&s, &request_id, &app_id, mode)? {
                let session = s.sessions.get(id).context("session_exited")?;
                ensure!(
                    !window_only || session.target.id == app_id,
                    "window_unavailable"
                );
                self.system.geometry(&session.target)?;
                return Ok(id.to_owned());
            }
            let ticket = s.isolation.generation;
            if isolated {
                s.isolation.authorize(ticket)?;
                if s.isolation.output.is_none() {
                    ensure!(
                        s.spare(&self.system.outputs()?).is_some(),
                        "display_extension_unavailable"
                    );
                }
            }
            (s.approved.get(&app_id).cloned(), ticket)
        };
        let from_window = listed.is_some();
        let target = if let Some(target) = listed {
            target
        } else {
            // A window.attach must never fall through to application activation.
            ensure!(!window_only, "window_unavailable");
            ensure!(
                self.system.application_approved(&app_id)?,
                "app_not_approved"
            );
            let start = {
                let mut s = self.state.lock().unwrap();
                ensure!(s.sharing, "sharing_disabled");
                if isolated {
                    s.isolation.authorize(ticket)?;
                }
                if let Some(id) = prior_request(&s, &request_id, &app_id, mode)? {
                    ensure!(s.sessions.contains_key(id), "session_exited");
                    return Ok(id.to_owned());
                }
                ensure!(s.sessions.len() < 16, "session_limit");
                if s.launch_attempts.contains_key(&request_id) {
                    false
                } else {
                    ensure!(
                        s.requests.len() + s.launch_attempts.len() < 1024,
                        "request_history_limit"
                    );
                    s.launch_attempts
                        .insert(request_id.clone(), (app_id.clone(), mode, ticket));
                    true
                }
            };
            if isolated {
                self.system.launch_isolated_application(&app_id, start)?
            } else {
                self.system.launch_application(&app_id, start)?
            }
        };
        ensure!(target.monitor.is_none(), "window_unavailable");
        let geometry = self.system.geometry(&target)?;
        let mut s = self.state.lock().unwrap();
        ensure!(s.sharing, "sharing_disabled");
        if isolated {
            s.isolation.authorize(ticket)?;
        }
        if let Some(id) = prior_request(&s, &request_id, &app_id, mode)? {
            ensure!(s.sessions.contains_key(id), "session_exited");
            return Ok(id.to_owned());
        }
        if from_window {
            ensure!(
                s.approved
                    .get(&app_id)
                    .is_some_and(|listed| listed.id == target.id
                        && listed.handle == target.handle
                        && listed.generation == target.generation
                        && listed.pid == target.pid
                        && listed.started == target.started),
                "window_unavailable"
            );
        }
        ensure!(
            s.requests.len() + s.launch_attempts.len()
                - usize::from(s.launch_attempts.contains_key(&request_id))
                < 1024,
            "request_history_limit"
        );
        let old = s
            .sessions
            .iter()
            .find(|(_, v)| v.target.id == target.id)
            .map(|(id, _)| id.clone());
        let id = if let Some(id) = old.as_ref().filter(|id| s.isolation.mode(id) == mode) {
            id.clone()
        } else {
            if let Some(id) = &old {
                ensure!(
                    isolated && s.sessions[id].controller.is_none(),
                    "session_controlled"
                );
            } else {
                ensure!(s.sessions.len() < 16, "session_limit");
            }
            let id = uuid::Uuid::new_v4().to_string();
            if isolated {
                s.isolate(self.system.as_mut(), &id, &target, geometry.title)?;
            } else {
                ensure!(
                    !s.adaptive.lock().unwrap().pending_isolation(&target),
                    "window_unavailable"
                );
            }
            if let Some(old) = old {
                s.sessions.remove(&old);
            }
            s.sessions.insert(
                id.clone(),
                Session {
                    app_id: app_id.clone(),
                    target,
                    controller: None,
                },
            );
            id
        };
        s.launch_attempts.remove(&request_id);
        s.requests.insert(request_id, (app_id, mode, id.clone()));
        Ok(id)
    }
}
