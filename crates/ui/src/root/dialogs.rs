//! Trust prompts (host keys and certificates) and the dialogs without a
//! module of their own, including the trusted servers list.

use application::{TrustDecision, TrustPrompt, TrustReason, TrustSubject};
use domain::Protocol;
use gpui::{AnyElement, Context, div, prelude::*, px};
use protocol_api::TlsCertificateProblem;
use storage::KnownHost;

use super::{Dialog, RootView, actions_row, plain_modal};
use crate::i18n::{t, tf, tn};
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
            button("trust-reject", t("Reject (do not connect)"), !changed).on_click(cx.listener(
                |this, _, _, cx| {
                    this.state
                        .update(cx, |s, cx| s.answer_prompt(TrustDecision::Reject, cx));
                },
            )),
        );
        if changed {
            actions = actions.child(
                danger_button("trust-replace", t("Replace the trusted key and connect")).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.state
                            .update(cx, |s, cx| s.answer_prompt(TrustDecision::AcceptAndRemember, cx));
                    }),
                ),
            );
        } else {
            actions = actions
                .child(
                    button("trust-once", t("Accept once"), false).on_click(cx.listener(|this, _, _, cx| {
                        this.state
                            .update(cx, |s, cx| s.answer_prompt(TrustDecision::AcceptOnce, cx));
                    })),
                )
                .child(
                    button("trust-save", t("Accept and remember"), false).on_click(cx.listener(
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
                let (label, local) = self
                    .state
                    .read(cx)
                    .session(id)
                    .map(|s| (s.label(), s.snapshot.protocol == Protocol::Local))
                    .unwrap_or_default();
                let body =
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .text_center()
                                .child(tf("Close “{name}”?", &[("name", &label)])),
                        )
                        .child(
                            div()
                                .debug_selector(|| "close-hint".into())
                                .text_xs()
                                .text_center()
                                .text_color(theme::muted())
                                .child(close_hint(local)),
                        )
                        .child(
                            actions_row()
                                .child(danger_button("close-confirm", t("Close session")).on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        this.dialog = None;
                                        this.state.update(cx, |s, cx| s.close_session(id, cx));
                                        cx.notify();
                                    }),
                                ))
                                .child(button("close-bg", t("Send to background"), false).on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        this.dialog = None;
                                        this.detach(id, cx);
                                        cx.notify();
                                    }),
                                ))
                                .child(button("close-cancel", t("Cancel"), false).on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.dialog = None;
                                        cx.notify();
                                    },
                                ))),
                        );
                plain_modal(t("Close session"), body.into_any_element())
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
                                .child(t("Loading…")),
                        )
                    }
                    Some(hosts) if hosts.is_empty() => {
                        body = body.child(
                            div()
                                .py_4()
                                .text_sm()
                                .text_center()
                                .text_color(theme::muted())
                                .child(t("No trusted server yet.")),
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
                                    .child(small_button(("forget", index), t("Forget")).on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            this.forget_host(forget.clone(), cx)
                                        }),
                                    )),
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
                        actions_row().child(button("hosts-close", t("Close"), false).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.dialog = None;
                                cx.notify();
                            },
                        ))),
                    );
                plain_modal(t("Trusted servers"), content.into_any_element())
            }
            Dialog::GroupName {
                group, name, error, ..
            } => {
                let title = if group.is_some() {
                    t("Rename group")
                } else {
                    t("New group")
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
                                if group.is_some() { t("Rename") } else { t("Create") },
                                true,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.submit_group_dialog(cx))),
                        )
                        .child(button("group-cancel", t("Cancel"), false).on_click(cx.listener(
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
                    0 => t("The group is empty.").to_owned(),
                    1 => t("Its connection is kept and becomes ungrouped.").to_owned(),
                    n => tn(
                        "Its {count} connection is kept and becomes ungrouped.",
                        "Its {count} connections are kept and become ungrouped.",
                        *n,
                        &[],
                    ),
                };
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .text_center()
                            .child(tf("Delete the group “{name}”?", &[("name", name)])),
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
                                danger_button("group-delete-confirm", t("Delete group"))
                                    .on_click(cx.listener(move |this, _, _, cx| this.delete_group(id, cx))),
                            )
                            .child(
                                button("group-delete-cancel", t("Cancel"), false).on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.dialog = None;
                                        cx.notify();
                                    },
                                )),
                            ),
                    );
                plain_modal(t("Delete group"), body.into_any_element())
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
                    t("Rename workspace")
                } else {
                    t("Save tabs as a workspace")
                };
                let count = workspace.profiles.len();
                let mut body = div().flex().flex_col().gap_2();
                if !renaming {
                    body = body.child(div().text_xs().text_center().text_color(theme::muted()).child(tn(
                        "{count} connection, in tab order. Opening the workspace connects it.",
                        "{count} connections, in tab order. Opening the workspace connects them all.",
                        count,
                        &[],
                    )));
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
                            button(
                                "workspace-save",
                                if renaming { t("Rename") } else { t("Save") },
                                true,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.submit_workspace_dialog(cx))),
                        )
                        .child(
                            button("workspace-cancel", t("Cancel"), false).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.dialog = None;
                                    cx.notify();
                                },
                            )),
                        ),
                );
                plain_modal(title, body.into_any_element())
            }
            Dialog::WorkspaceCapacity { name, plan } => {
                let reuse = plan.reused();
                let detail = if plan.can_open() {
                    t(
                        "Open what fits in the listed order? Existing sessions move to this window. No sessions will close.",
                    )
                } else {
                    t("No sessions fit. Close a session to free a slot and try again.")
                };
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .text_center()
                    .child(div().text_sm().truncate().child(name.clone()))
                    .child(div().text_sm().child(tf(
                        "{used} of {limit} session slots in use, including background sessions.",
                        &[("used", &plan.used), ("limit", &plan.limit)],
                    )))
                    .child(div().text_sm().child(tf(
                        "Reuse {reuse}  ·  Start {start}  ·  Skip {skip}",
                        &[
                            ("reuse", &reuse),
                            ("start", &plan.new_sessions),
                            ("skip", &(plan.skipped + plan.missing)),
                        ],
                    )))
                    .child(div().text_xs().text_color(theme::muted()).child(detail))
                    .child(
                        actions_row()
                            .when(plan.can_open(), |row| {
                                row.child(
                                    button("workspace-partial", t("Open what fits"), true)
                                        .debug_selector(|| "workspace-partial".into())
                                        .on_click(cx.listener(|this, _, _, cx| this.confirm_workspace(cx))),
                                )
                            })
                            .child(
                                button("workspace-limit-cancel", t("Cancel"), false)
                                    .debug_selector(|| "workspace-limit-cancel".into())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.dialog = None;
                                        this.advance_connect_queue(cx);
                                        cx.notify();
                                    })),
                            ),
                    );
                plain_modal(t("Session limit exceeded"), body.into_any_element())
            }
            Dialog::DeleteWorkspace { id, name } => {
                let id = *id;
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .text_center()
                            .child(tf("Delete the workspace “{name}”?", &[("name", name)])),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_center()
                            .text_color(theme::muted())
                            .child(t("Its connections and open sessions are kept.")),
                    )
                    .child(
                        actions_row()
                            .child(
                                danger_button("workspace-delete-confirm", t("Delete workspace")).on_click(
                                    cx.listener(move |this, _, _, cx| this.delete_workspace(id, cx)),
                                ),
                            )
                            .child(button("workspace-delete-cancel", t("Cancel"), false).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.dialog = None;
                                    cx.notify();
                                }),
                            )),
                    );
                plain_modal(t("Delete workspace"), body.into_any_element())
            }
            Dialog::DeleteProfile { id, name, sessions } => {
                let id = *id;
                let sessions_text = match sessions {
                    0 => t("It has no open session.").to_owned(),
                    1 => t("Its open session keeps running until you close it.").to_owned(),
                    n => tn(
                        "Its {count} open session keeps running until you close it.",
                        "Its {count} open sessions keep running until you close them.",
                        *n,
                        &[],
                    ),
                };
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .text_center()
                            .child(tf("Delete the connection “{name}”?", &[("name", name)])),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_center()
                            .text_color(theme::muted())
                            .child(sessions_text),
                    )
                    .child(div().text_xs().text_center().text_color(theme::muted()).child(t(
                        "Its saved password or passphrase is removed from the system keychain.",
                    )))
                    .child(
                        actions_row()
                            .child(
                                danger_button("profile-delete-confirm", t("Delete connection"))
                                    .on_click(cx.listener(move |this, _, _, cx| this.delete_profile(id, cx))),
                            )
                            .child(button("profile-delete-cancel", t("Cancel"), false).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.dialog = None;
                                    cx.notify();
                                }),
                            )),
                    );
                plain_modal(t("Delete connection"), body.into_any_element())
            }
            Dialog::Quit => {
                let count = self.state.read(cx).open_session_count();
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_sm().text_center().child(tn(
                        "{count} session is open. Quitting closes it.",
                        "{count} sessions are open. Quitting closes all of them.",
                        count,
                        &[],
                    )))
                    .child(
                        actions_row()
                            .child(
                                danger_button("quit-confirm", t("Close all sessions and quit"))
                                    .on_click(cx.listener(|this, _, _, cx| this.quit_all(cx))),
                            )
                            .child(button("quit-cancel", t("Cancel"), false).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.dialog = None;
                                    cx.notify();
                                },
                            ))),
                    );
                plain_modal(t("Quit Pearl Solutions Remote Client"), body.into_any_element())
            }
            Dialog::RestartForUpdate => {
                let count = self.state.read(cx).open_session_count();
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_sm().text_center().child(tn(
                        "{count} session is open. Restarting to finish the update closes it.",
                        "{count} sessions are open. Restarting to finish the update closes all of them.",
                        count,
                        &[],
                    )))
                    .child(
                        actions_row()
                            .child(
                                danger_button("restart-confirm", t("Close all sessions and restart"))
                                    .on_click(cx.listener(|this, _, _, cx| this.restart_now(cx))),
                            )
                            .child(button("restart-later", t("Later"), false).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.dialog = None;
                                    cx.notify();
                                },
                            ))),
                    );
                plain_modal(t("Restart to update"), body.into_any_element())
            }
        }
    }
}

/// What closing a live session does, for the close dialog: a local
/// terminal has no remote side.
pub(crate) fn close_hint(local: bool) -> &'static str {
    if local {
        t("Closing ends the local terminal and its shell. Sending it to the background keeps it running.")
    } else {
        t("Closing ends the remote session. Sending it to the background keeps it connected.")
    }
}

/// Translated [`TlsCertificateProblem::describe`].
fn tls_problem(problem: TlsCertificateProblem) -> &'static str {
    match problem {
        TlsCertificateProblem::UnknownIssuer => t("issued by an unknown or untrusted authority"),
        TlsCertificateProblem::Expired => t("expired"),
        TlsCertificateProblem::NotYetValid => t("not valid yet"),
        TlsCertificateProblem::Revoked => t("revoked by its issuer"),
        TlsCertificateProblem::NotValidForName => t("issued for a different name"),
        TlsCertificateProblem::Other => t("refused by the system for another reason"),
    }
}

/// Title, detail lines and whether the identity changed, for a trust prompt.
pub(crate) fn prompt_content(prompt: &TrustPrompt) -> (&'static str, Vec<String>, bool) {
    match (&prompt.subject, &prompt.reason) {
        (TrustSubject::SshHostKey(key), reason) => {
            let changed = matches!(reason, TrustReason::Changed { .. });
            let mut lines = vec![
                tf("Host: {host}:{port}", &[("host", &key.host), ("port", &key.port)]),
                tf("Key type: {type}", &[("type", &key.algorithm)]),
                tf("Fingerprint: {fingerprint}", &[("fingerprint", &key.fingerprint)]),
            ];
            match reason {
                TrustReason::Changed { previous_fingerprint } => {
                    lines.push(tf(
                        "Previously trusted: {fingerprint}",
                        &[("fingerprint", previous_fingerprint)],
                    ));
                    lines.push(t("The server key CHANGED. This may be an attack (man-in-the-middle). Only replace it if you know the server was reinstalled or its key rotated.").into());
                }
                TrustReason::Unknown { other_keys_known } => {
                    lines.push(t("This server has never been seen. Compare the fingerprint with the one provided by its administrator.").into());
                    if *other_keys_known {
                        lines.push(t("Keys of another type are already trusted for this host.").into());
                    }
                }
            }
            (
                if changed {
                    t("SSH host key changed")
                } else {
                    t("Unknown SSH host key")
                },
                lines,
                changed,
            )
        }
        (TrustSubject::RdpCertificate(cert), reason) => {
            let changed = matches!(reason, TrustReason::Changed { .. });
            let mut lines = vec![
                if cert.gateway {
                    tf(
                        "RD Gateway: {host}:{port}",
                        &[("host", &cert.host), ("port", &cert.port)],
                    )
                } else {
                    tf(
                        "Host: {host}:{port}",
                        &[("host", &cert.host), ("port", &cert.port)],
                    )
                },
                tf("Common name: {name}", &[("name", &cert.common_name)]),
                tf("Subject: {subject}", &[("subject", &cert.subject)]),
                tf("Issuer: {issuer}", &[("issuer", &cert.issuer)]),
                tf(
                    "Fingerprint: {fingerprint}",
                    &[("fingerprint", &cert.fingerprint)],
                ),
            ];
            if cert.gateway {
                lines.push(
                    t("This is the certificate of the RD Gateway the connection goes through, not of the remote computer.")
                        .into(),
                );
            }
            if cert.name_mismatch {
                lines.push(t("Warning: the certificate name does not match the host.").into());
            }
            if let TrustReason::Changed { previous_fingerprint } = reason {
                lines.push(tf(
                    "Previously trusted: {fingerprint}",
                    &[("fingerprint", previous_fingerprint)],
                ));
                lines.push(t("The certificate CHANGED. Only replace it if you know it was renewed.").into());
            } else {
                lines.push(
                    t("The certificate could not be verified by the system (self-signed or unknown authority).")
                        .into(),
                );
            }
            (
                match (changed, cert.gateway) {
                    (true, false) => t("RDP certificate changed"),
                    (false, false) => t("Untrusted RDP certificate"),
                    (true, true) => t("RD Gateway certificate changed"),
                    (false, true) => t("Untrusted RD Gateway certificate"),
                },
                lines,
                changed,
            )
        }
        (TrustSubject::TlsCertificate(cert), reason) => {
            let changed = matches!(reason, TrustReason::Changed { .. });
            let mut lines = vec![
                tf(
                    "Host: {host}:{port}",
                    &[("host", &cert.host), ("port", &cert.port)],
                ),
                tf("Common name: {name}", &[("name", &cert.common_name)]),
                tf("Subject: {subject}", &[("subject", &cert.subject)]),
                tf("Issuer: {issuer}", &[("issuer", &cert.issuer)]),
                tf(
                    "Problem: the certificate is {problem}.",
                    &[("problem", &tls_problem(cert.problem))],
                ),
                tf(
                    "Fingerprint: {fingerprint}",
                    &[("fingerprint", &cert.fingerprint)],
                ),
            ];
            if cert.name_mismatch {
                lines.push(t("Warning: the certificate name does not match the host.").into());
            }
            if let TrustReason::Changed { previous_fingerprint } = reason {
                lines.push(tf(
                    "Previously trusted: {fingerprint}",
                    &[("fingerprint", previous_fingerprint)],
                ));
                lines.push(t("The certificate CHANGED. This may be an attack (man-in-the-middle). Only replace it if you know it was renewed.").into());
            } else {
                lines.push(t("The system could not verify this certificate. Nothing, not even your user name, is sent until you decide.").into());
            }
            (
                if changed {
                    t("FTPS certificate changed")
                } else {
                    t("Untrusted FTPS certificate")
                },
                lines,
                changed,
            )
        }
    }
}
