//! Export and import of the connections as a password-encrypted archive
//! (ADR 0023). Imports also accept the JSON exports of earlier versions.

use application::import_export::archive::{ARCHIVE_EXTENSION, MIN_PASSWORD_CHARS};
use domain::SecretString;
use gpui::{AnyElement, AppContext, Context, Entity, Subscription, div, prelude::*};

use super::{Dialog, RootView, actions_row, plain_modal};
use crate::brand;
use crate::state::NoticeLevel;
use crate::text_input::{Submitted, TextInput};
use crate::theme;
use crate::widgets::{button, checkbox};

/// State of the export or import dialog.
pub(crate) struct TransferDialog {
    pub(crate) export: bool,
    pub(crate) path: Entity<TextInput>,
    pub(crate) password: Entity<TextInput>,
    /// Export only: the password typed again.
    pub(crate) confirm: Entity<TextInput>,
    /// Export only: the saved passwords go into the archive.
    pub(crate) include_secrets: bool,
    pub(crate) error: Option<String>,
    _submit: Vec<Subscription>,
}

impl RootView {
    pub(crate) fn open_transfer(&mut self, export: bool, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        let default = self
            .state
            .read(cx)
            .services
            .downloads_dir()
            .join(format!("{}-connections.{ARCHIVE_EXTENSION}", brand::APP_ID))
            .display()
            .to_string();
        let path = cx.new(|cx| TextInput::new(cx, "File path").with_text(default));
        let password = cx.new(|cx| TextInput::new(cx, "Archive password").masked());
        let confirm = cx.new(|cx| TextInput::new(cx, "Confirm the password").masked());
        let submit = [&path, &password, &confirm]
            .into_iter()
            .map(|input| {
                cx.subscribe(input, |this: &mut Self, _, _: &Submitted, cx| {
                    this.run_transfer(cx)
                })
            })
            .collect();
        self.dialog = Some(Dialog::Transfer(Box::new(TransferDialog {
            export,
            path,
            password,
            confirm,
            include_secrets: false,
            error: None,
            _submit: submit,
        })));
        cx.notify();
    }

    pub(crate) fn run_transfer(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Transfer(dialog)) = &mut self.dialog else {
            return;
        };
        let path = dialog.path.read(cx).text().trim().to_owned();
        let password = dialog.password.read(cx).text().to_owned();
        let problem = if path.is_empty() {
            Some("Enter the path of the file.".to_owned())
        } else if dialog.export && password.chars().count() < MIN_PASSWORD_CHARS {
            Some(format!(
                "The password must have at least {MIN_PASSWORD_CHARS} characters."
            ))
        } else if dialog.export && dialog.confirm.read(cx).text() != password {
            Some("The two passwords differ.".to_owned())
        } else {
            None
        };
        if let Some(problem) = problem {
            dialog.error = Some(problem);
            cx.notify();
            return;
        }
        let (export, include_secrets) = (dialog.export, dialog.include_secrets);
        self.dialog = None;
        let path = std::path::PathBuf::from(path);
        let password = SecretString::new(password);
        self.state.update(cx, |state, cx| {
            let services = state.services.clone();
            if export {
                state.run_async(
                    cx,
                    async move { services.export_archive(path, password, include_secrets).await },
                    move |state, result, cx| match result {
                        Ok(report) => {
                            let mut text = format!("{} connection(s) exported", report.profiles);
                            if include_secrets {
                                text.push_str(&format!(" with {} saved password(s)", report.secrets));
                            }
                            text.push_str(". The archive cannot be opened without its password.");
                            state.notify_user(NoticeLevel::Info, text, cx);
                        }
                        Err(err) => {
                            state.notify_user(NoticeLevel::Error, format!("Export failed: {err}"), cx)
                        }
                    },
                );
            } else {
                let password = (!password.expose().is_empty()).then_some(password);
                state.run_async(
                    cx,
                    async move { services.import_from(path, password).await },
                    |state, result, cx| match result {
                        Ok(report) => {
                            let mut text = format!("{} connection(s) imported", report.imported);
                            if report.secrets > 0 {
                                text.push_str(&format!(", {} password(s) saved", report.secrets));
                            }
                            if report.secrets_not_saved > 0 {
                                text.push_str(&format!(
                                    ", {} password(s) could not be saved",
                                    report.secrets_not_saved
                                ));
                            }
                            if !report.rejected.is_empty() {
                                text.push_str(&format!(
                                    ", {} invalid entr(y/ies) skipped",
                                    report.rejected.len()
                                ));
                            }
                            text.push('.');
                            let level = if report.secrets_not_saved > 0 {
                                NoticeLevel::Error
                            } else {
                                NoticeLevel::Info
                            };
                            state.notify_user(level, text, cx);
                            state.reload_catalog(cx);
                        }
                        Err(err) => {
                            state.notify_user(NoticeLevel::Error, format!("Import failed: {err}"), cx)
                        }
                    },
                );
            }
        });
        cx.notify();
    }

    pub(super) fn render_transfer(&self, dialog: &TransferDialog, cx: &mut Context<Self>) -> AnyElement {
        let (title, hint, action) = if dialog.export {
            (
                "Export connections",
                "Connections and groups are written to an archive encrypted with the password you choose. Keep it: the archive cannot be opened without it.",
                "Export",
            )
        } else {
            (
                "Import connections",
                "Enter the password of the archive. JSON exports of earlier versions need none. Existing connections are never overwritten.",
                "Import",
            )
        };
        let hint_text = |text: &'static str| {
            div()
                .text_xs()
                .text_center()
                .text_color(theme::muted())
                .child(text)
        };
        let mut body = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(hint_text(hint))
            .child(dialog.path.clone())
            .child(dialog.password.clone());
        if dialog.export {
            body = body.child(dialog.confirm.clone()).child(
                checkbox(
                    "transfer-secrets",
                    "Include the saved passwords",
                    dialog.include_secrets,
                )
                .debug_selector(|| "transfer-secrets".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(Dialog::Transfer(dialog)) = &mut this.dialog {
                        dialog.include_secrets = !dialog.include_secrets;
                    }
                    cx.notify();
                })),
            );
            if dialog.include_secrets {
                body = body.child(hint_text(
                    "Anyone who has the archive and its password gets these passwords.",
                ));
            }
        }
        if let Some(error) = &dialog.error {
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
                    button("transfer-run", action, true)
                        .debug_selector(|| "transfer-run".into())
                        .on_click(cx.listener(|this, _, _, cx| this.run_transfer(cx))),
                )
                .child(
                    button("transfer-cancel", "Cancel", false).on_click(cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    })),
                ),
        );
        plain_modal(title, body.into_any_element())
    }
}
