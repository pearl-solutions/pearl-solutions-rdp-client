//! Trust prompts (host keys and certificates) and the dialogs without a
//! module of their own, including the trusted servers list.

use application::{TrustDecision, TrustPrompt, TrustReason, TrustSubject};
use gpui::{AnyElement, Context, div, prelude::*, px};
use storage::KnownHost;

use super::{Dialog, RootView, actions_row, plain_modal};
use crate::state::NoticeLevel;
use crate::theme;
use crate::widgets::{button, danger_button, small_button};

impl RootView {
    pub(crate) fn open_known_hosts(&mut self, cx: &mut Context<Self>) {
        self.dialog = Some(Dialog::KnownHosts(None));
        let root = cx.entity().downgrade();
        self.state.update(cx, |state, cx| {
            let services = state.services.clone();
            state.run_async(
                cx,
                async move { services.known_hosts().await },
                move |state, result, cx| match result {
                    Ok(hosts) => {
                        let _ = root.update(cx, |root, cx| {
                            if let Some(Dialog::KnownHosts(slot)) = &mut root.dialog {
                                *slot = Some(hosts);
                            }
                            cx.notify();
                        });
                    }
                    Err(err) => state.notify_user(NoticeLevel::Error, format!("{err}"), cx),
                },
            );
        });
        cx.notify();
    }

    fn forget_host(&mut self, host: KnownHost, cx: &mut Context<Self>) {
        let root = cx.entity().downgrade();
        self.state.update(cx, |state, cx| {
            let services = state.services.clone();
            state.run_async(
                cx,
                async move {
                    services
                        .forget_known_host(host.protocol, host.host.clone(), host.port)
                        .await?;
                    services.known_hosts().await
                },
                move |state, result, cx| match result {
                    Ok(hosts) => {
                        let _ = root.update(cx, |root, cx| {
                            root.dialog = Some(Dialog::KnownHosts(Some(hosts)));
                            cx.notify();
                        });
                    }
                    Err(err) => state.notify_user(NoticeLevel::Error, format!("{err}"), cx),
                },
            );
        });
    }

    pub(super) fn render_prompt(&self, prompt: &TrustPrompt, cx: &mut Context<Self>) -> AnyElement {
        let (title, lines, changed) = prompt_content(prompt);
        let mut body = div()
            .flex()
            .flex_col()
            .gap_1()
            .p_3()
            .rounded_md()
            .bg(theme::background())
            .border_1()
            // A changed identity (possible interception) gets a red frame.
            .border_color(if changed { theme::danger() } else { theme::border() });
        for line in lines {
            body = body.child(div().text_sm().child(line));
        }
        let mut actions = actions_row().child(
            button("trust-reject", "Reject (do not connect)", !changed).on_click(cx.listener(
                |this, _, _, cx| {
                    this.state
                        .update(cx, |s, cx| s.answer_prompt(TrustDecision::Reject, cx));
                },
            )),
        );
        if changed {
            actions = actions.child(
                danger_button("trust-replace", "Replace the trusted key and connect").on_click(cx.listener(
                    |this, _, _, cx| {
                        this.state
                            .update(cx, |s, cx| s.answer_prompt(TrustDecision::AcceptAndRemember, cx));
                    },
                )),
            );
        } else {
            actions = actions
                .child(
                    button("trust-once", "Accept once", false).on_click(cx.listener(|this, _, _, cx| {
                        this.state
                            .update(cx, |s, cx| s.answer_prompt(TrustDecision::AcceptOnce, cx));
                    })),
                )
                .child(
                    button("trust-save", "Accept and remember", false).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.state
                                .update(cx, |s, cx| s.answer_prompt(TrustDecision::AcceptAndRemember, cx));
                        },
                    )),
                );
        }
        plain_modal(
            title,
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(body)
                .child(actions)
                .into_any_element(),
        )
    }

    pub(super) fn render_dialog(&self, dialog: &Dialog, cx: &mut Context<Self>) -> AnyElement {
        match dialog {
            Dialog::Dashboard { .. } => self.render_dashboard(cx),
            Dialog::BulkImport(import) => self.render_bulk_import(import, cx),
            Dialog::Selection(selection) => self.render_selection(selection, cx),
            Dialog::BatchEdit(edit) => self.render_batch_edit(edit, cx),
            Dialog::Credentials { .. } => self.render_credentials(dialog, cx),
            Dialog::CloseSession(id) => {
                let id = *id;
                let label = self
                    .state
                    .read(cx)
                    .session(id)
                    .map(|s| s.label())
                    .unwrap_or_default();
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_sm().text_center().child(format!("Close “{label}”?")))
                    .child(div().text_xs().text_center().text_color(theme::muted()).child(
                        "Closing ends the remote session. Sending it to the background keeps it connected.",
                    ))
                    .child(
                        actions_row()
                            .child(
                                danger_button("close-confirm", "Close session").on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.dialog = None;
                                        this.state.update(cx, |s, cx| s.close_session(id, cx));
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                button("close-bg", "Send to background", false).on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.dialog = None;
                                        this.detach(id, cx);
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(button("close-cancel", "Cancel", false).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.dialog = None;
                                    cx.notify();
                                },
                            ))),
                    );
                plain_modal("Close session", body.into_any_element())
            }
            Dialog::Transfer(dialog) => self.render_transfer(dialog, cx),
            Dialog::About { copied } => self.render_about(*copied, cx),
            Dialog::KnownHosts(hosts) => {
                let mut body = div()
                    .id("known-hosts")
                    .flex()
                    .flex_col()
                    .gap_1()
                    .max_h(px(420.0))
                    .overflow_y_scroll();
                match hosts {
                    None => {
                        body = body.child(
                            div()
                                .py_4()
                                .text_sm()
                                .text_center()
                                .text_color(theme::muted())
                                .child("Loading…"),
                        )
                    }
                    Some(hosts) if hosts.is_empty() => {
                        body = body.child(
                            div()
                                .py_4()
                                .text_sm()
                                .text_center()
                                .text_color(theme::muted())
                                .child("No trusted server yet."),
                        );
                    }
                    Some(hosts) => {
                        for (index, host) in hosts.iter().enumerate() {
                            let forget = host.clone();
                            body = body.child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .child(div().text_sm().child(format!(
                                                "{} {}:{} ({})",
                                                host.protocol, host.host, host.port, host.key_type
                                            )))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme::muted())
                                                    .child(host.fingerprint.clone()),
                                            ),
                                    )
                                    .child(small_button(("forget", index), "Forget").on_click(cx.listener(
                                        move |this, _, _, cx| this.forget_host(forget.clone(), cx),
                                    ))),
                            );
                        }
                    }
                }
                let content = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(body)
                    .child(
                        actions_row().child(button("hosts-close", "Close", false).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.dialog = None;
                                cx.notify();
                            },
                        ))),
                    );
                plain_modal("Trusted servers", content.into_any_element())
            }
            Dialog::GroupName {
                group, name, error, ..
            } => {
                let title = if group.is_some() {
                    "Rename group"
                } else {
                    "New group"
                };
                let mut body = div().flex().flex_col().gap_2().child(name.clone());
                if let Some(error) = error {
                    body = body.child(
                        div()
                            .text_xs()
                            .text_center()
                            .text_color(theme::danger())
                            .child(error.clone()),
                    );
                }
                body = body.child(
                    actions_row()
                        .child(
                            button(
                                "group-save",
                                if group.is_some() { "Rename" } else { "Create" },
                                true,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.submit_group_dialog(cx))),
                        )
                        .child(button("group-cancel", "Cancel", false).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.dialog = None;
                                cx.notify();
                            },
                        ))),
                );
                plain_modal(title, body.into_any_element())
            }
            Dialog::DeleteGroup { id, name, count } => {
                let id = *id;
                let detail = match count {
                    0 => "The group is empty.".to_owned(),
                    1 => "Its connection is kept and becomes ungrouped.".to_owned(),
                    n => format!("Its {n} connections are kept and become ungrouped."),
                };
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .text_center()
                            .child(format!("Delete the group “{name}”?")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_center()
                            .text_color(theme::muted())
                            .child(detail),
                    )
                    .child(
                        actions_row()
                            .child(
                                danger_button("group-delete-confirm", "Delete group")
                                    .on_click(cx.listener(move |this, _, _, cx| this.delete_group(id, cx))),
                            )
                            .child(
                                button("group-delete-cancel", "Cancel", false).on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.dialog = None;
                                        cx.notify();
                                    },
                                )),
                            ),
                    );
                plain_modal("Delete group", body.into_any_element())
            }
            Dialog::WorkspaceName {
                workspace,
                name,
                error,
                ..
            } => {
                let renaming = self
                    .state
                    .read(cx)
                    .catalog
                    .workspaces
                    .iter()
                    .any(|w| w.id == workspace.id);
                let title = if renaming {
                    "Rename workspace"
                } else {
                    "Save tabs as a workspace"
                };
                let count = workspace.profiles.len();
                let mut body = div().flex().flex_col().gap_2();
                if !renaming {
                    body = body.child(
                        div()
                            .text_xs()
                            .text_center()
                            .text_color(theme::muted())
                            .child(format!(
                                "{count} connection(s), in tab order. Opening the workspace connects them all."
                            )),
                    );
                }
                body = body.child(name.clone());
                if let Some(error) = error {
                    body = body.child(
                        div()
                            .text_xs()
                            .text_center()
                            .text_color(theme::danger())
                            .child(error.clone()),
                    );
                }
                body = body.child(
                    actions_row()
                        .child(
                            button("workspace-save", if renaming { "Rename" } else { "Save" }, true)
                                .on_click(cx.listener(|this, _, _, cx| this.submit_workspace_dialog(cx))),
                        )
                        .child(button("workspace-cancel", "Cancel", false).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.dialog = None;
                                cx.notify();
                            },
                        ))),
                );
                plain_modal(title, body.into_any_element())
            }
            Dialog::WorkspaceCapacity { name, plan } => {
                let reuse = plan.reused();
                let detail = if plan.can_open() {
                    "Open what fits in the listed order? Existing sessions move to this window. No sessions will close."
                } else {
                    "No sessions fit. Close a session to free a slot and try again."
                };
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .text_center()
                    .child(div().text_sm().truncate().child(name.clone()))
                    .child(div().text_sm().child(format!(
                        "{} of {} session slots in use, including background sessions.",
                        plan.used, plan.limit
                    )))
                    .child(div().text_sm().child(format!(
                        "Reuse {reuse}  ·  Start {}  ·  Skip {}",
                        plan.new_sessions,
                        plan.skipped + plan.missing
                    )))
                    .child(div().text_xs().text_color(theme::muted()).child(detail))
                    .child(
                        actions_row()
                            .when(plan.can_open(), |row| {
                                row.child(
                                    button("workspace-partial", "Open what fits", true)
                                        .debug_selector(|| "workspace-partial".into())
                                        .on_click(cx.listener(|this, _, _, cx| this.confirm_workspace(cx))),
                                )
                            })
                            .child(
                                button("workspace-limit-cancel", "Cancel", false)
                                    .debug_selector(|| "workspace-limit-cancel".into())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.dialog = None;
                                        this.advance_connect_queue(cx);
                                        cx.notify();
                                    })),
                            ),
                    );
                plain_modal("Session limit exceeded", body.into_any_element())
            }
            Dialog::DeleteWorkspace { id, name } => {
                let id = *id;
                let body =
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .text_center()
                                .child(format!("Delete the workspace “{name}”?")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_center()
                                .text_color(theme::muted())
                                .child("Its connections and open sessions are kept."),
                        )
                        .child(
                            actions_row()
                                .child(
                                    danger_button("workspace-delete-confirm", "Delete workspace").on_click(
                                        cx.listener(move |this, _, _, cx| this.delete_workspace(id, cx)),
                                    ),
                                )
                                .child(button("workspace-delete-cancel", "Cancel", false).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.dialog = None;
                                        cx.notify();
                                    }),
                                )),
                        );
                plain_modal("Delete workspace", body.into_any_element())
            }
            Dialog::DeleteProfile { id, name, sessions } => {
                let id = *id;
                let sessions_text = match sessions {
                    0 => "It has no open session.".to_owned(),
                    1 => "Its open session keeps running until you close it.".to_owned(),
                    n => format!("Its {n} open sessions keep running until you close them."),
                };
                let body =
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .text_center()
                                .child(format!("Delete the connection “{name}”?")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_center()
                                .text_color(theme::muted())
                                .child(sessions_text),
                        )
                        .child(
                            div().text_xs().text_center().text_color(theme::muted()).child(
                                "Its saved password or passphrase is removed from the system keychain.",
                            ),
                        )
                        .child(
                            actions_row()
                                .child(
                                    danger_button("profile-delete-confirm", "Delete connection").on_click(
                                        cx.listener(move |this, _, _, cx| this.delete_profile(id, cx)),
                                    ),
                                )
                                .child(button("profile-delete-cancel", "Cancel", false).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.dialog = None;
                                        cx.notify();
                                    }),
                                )),
                        );
                plain_modal("Delete connection", body.into_any_element())
            }
            Dialog::Quit => {
                let count = self.state.read(cx).open_session_count();
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_sm().text_center().child(format!(
                        "{count} session(s) are open. Quitting closes all of them."
                    )))
                    .child(
                        actions_row()
                            .child(
                                danger_button("quit-confirm", "Close all sessions and quit")
                                    .on_click(cx.listener(|this, _, _, cx| this.quit_all(cx))),
                            )
                            .child(button("quit-cancel", "Cancel", false).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.dialog = None;
                                    cx.notify();
                                },
                            ))),
                    );
                plain_modal("Quit Pearl Solutions Remote Client", body.into_any_element())
            }
            Dialog::RestartForUpdate => {
                let count = self.state.read(cx).open_session_count();
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_sm().text_center().child(format!(
                        "{count} session(s) are open. Restarting to finish the update closes all of them."
                    )))
                    .child(
                        actions_row()
                            .child(
                                danger_button("restart-confirm", "Close all sessions and restart")
                                    .on_click(cx.listener(|this, _, _, cx| this.restart_now(cx))),
                            )
                            .child(button("restart-later", "Later", false).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.dialog = None;
                                    cx.notify();
                                },
                            ))),
                    );
                plain_modal("Restart to update", body.into_any_element())
            }
        }
    }
}

/// Title, detail lines and whether the identity changed, for a trust prompt.
pub(crate) fn prompt_content(prompt: &TrustPrompt) -> (&'static str, Vec<String>, bool) {
    match (&prompt.subject, &prompt.reason) {
        (TrustSubject::SshHostKey(key), reason) => {
            let changed = matches!(reason, TrustReason::Changed { .. });
            let mut lines = vec![
                format!("Host: {}:{}", key.host, key.port),
                format!("Key type: {}", key.algorithm),
                format!("Fingerprint: {}", key.fingerprint),
            ];
            match reason {
                TrustReason::Changed { previous_fingerprint } => {
                    lines.push(format!("Previously trusted: {previous_fingerprint}"));
                    lines.push("The server key CHANGED. This may be an attack (man-in-the-middle). Only replace it if you know the server was reinstalled or its key rotated.".into());
                }
                TrustReason::Unknown { other_keys_known } => {
                    lines.push("This server has never been seen. Compare the fingerprint with the one provided by its administrator.".into());
                    if *other_keys_known {
                        lines.push("Keys of another type are already trusted for this host.".into());
                    }
                }
            }
            (
                if changed {
                    "SSH host key changed"
                } else {
                    "Unknown SSH host key"
                },
                lines,
                changed,
            )
        }
        (TrustSubject::RdpCertificate(cert), reason) => {
            let changed = matches!(reason, TrustReason::Changed { .. });
            let mut lines = vec![
                if cert.gateway {
                    format!("RD Gateway: {}:{}", cert.host, cert.port)
                } else {
                    format!("Host: {}:{}", cert.host, cert.port)
                },
                format!("Common name: {}", cert.common_name),
                format!("Subject: {}", cert.subject),
                format!("Issuer: {}", cert.issuer),
                format!("Fingerprint: {}", cert.fingerprint),
            ];
            if cert.gateway {
                lines.push(
                    "This is the certificate of the RD Gateway the connection goes through, not of the remote computer."
                        .into(),
                );
            }
            if cert.name_mismatch {
                lines.push("Warning: the certificate name does not match the host.".into());
            }
            if let TrustReason::Changed { previous_fingerprint } = reason {
                lines.push(format!("Previously trusted: {previous_fingerprint}"));
                lines.push("The certificate CHANGED. Only replace it if you know it was renewed.".into());
            } else {
                lines.push(
                    "The certificate could not be verified by the system (self-signed or unknown authority)."
                        .into(),
                );
            }
            (
                match (changed, cert.gateway) {
                    (true, false) => "RDP certificate changed",
                    (false, false) => "Untrusted RDP certificate",
                    (true, true) => "RD Gateway certificate changed",
                    (false, true) => "Untrusted RD Gateway certificate",
                },
                lines,
                changed,
            )
        }
        (TrustSubject::TlsCertificate(cert), reason) => {
            let changed = matches!(reason, TrustReason::Changed { .. });
            let mut lines = vec![
                format!("Host: {}:{}", cert.host, cert.port),
                format!("Common name: {}", cert.common_name),
                format!("Subject: {}", cert.subject),
                format!("Issuer: {}", cert.issuer),
                format!("Problem: the certificate is {}.", cert.problem.describe()),
                format!("Fingerprint: {}", cert.fingerprint),
            ];
            if cert.name_mismatch {
                lines.push("Warning: the certificate name does not match the host.".into());
            }
            if let TrustReason::Changed { previous_fingerprint } = reason {
                lines.push(format!("Previously trusted: {previous_fingerprint}"));
                lines.push("The certificate CHANGED. This may be an attack (man-in-the-middle). Only replace it if you know it was renewed.".into());
            } else {
                lines.push("The system could not verify this certificate. Nothing, not even your user name, is sent until you decide.".into());
            }
            (
                if changed {
                    "FTPS certificate changed"
                } else {
                    "Untrusted FTPS certificate"
                },
                lines,
                changed,
            )
        }
    }
}
