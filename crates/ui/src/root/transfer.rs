//! Export and import of the connections as a password-encrypted archive
//! (ADR 0023). Imports also accept the JSON exports of earlier versions.

use application::import_export::archive::{ARCHIVE_EXTENSION, MIN_PASSWORD_CHARS};
use domain::SecretString;
use std::path::PathBuf;

use gpui::{AnyElement, AppContext, Context, Entity, PathPromptOptions, Subscription, div, prelude::*};

use super::{Dialog, RootView, actions_row, plain_modal};
use crate::brand;
use crate::i18n::{t, t_key, tf, tn};
use crate::state::NoticeLevel;
use crate::text_input::{Submitted, TextInput};
use crate::theme;
use crate::widgets::{button, checkbox, small_button};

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
        let path = cx.new(|cx| TextInput::new(cx, t_key("File path")).with_text(default));
        let password = cx.new(|cx| TextInput::new(cx, t_key("Archive password")).masked());
        let confirm = cx.new(|cx| TextInput::new(cx, t_key("Confirm the password")).masked());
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

    /// Picks the file in the system dialog and puts its path in the field.
    pub(crate) fn browse_transfer_path(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Transfer(dialog)) = &self.dialog else {
            return;
        };
        // The macOS and Linux pickers are not modal: the result only goes
        // to the dialog that asked for it.
        let target = dialog.path.entity_id();
        let typed = PathBuf::from(dialog.path.read(cx).text().trim());
        let picked = if dialog.export {
            let dir = typed
                .parent()
                .filter(|dir| !dir.as_os_str().is_empty())
                .unwrap_or_else(|| self.state.read(cx).services.downloads_dir())
                .to_path_buf();
            let name = typed.file_name().map(|n| n.to_string_lossy().into_owned());
            Ok(cx.prompt_for_new_path(&dir, name.as_deref()))
        } else {
            Err(cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: None,
            }))
        };
        cx.spawn(async move |this, cx| {
            let picked = match picked {
                Ok(new_path) => new_path.await,
                Err(paths) => paths
                    .await
                    .map(|r| r.map(|paths| paths.and_then(|p| p.into_iter().next()))),
            };
            let _ = this.update(cx, |this, cx| {
                let Some(Dialog::Transfer(dialog)) = &mut this.dialog else {
                    return;
                };
                if dialog.path.entity_id() != target {
                    return;
                }
                match picked {
                    Ok(Ok(Some(path))) => {
                        let text = path.display().to_string();
                        dialog.path.update(cx, |input, cx| input.set_text(text, cx));
                        dialog.error = None;
                    }
                    Ok(Err(err)) => {
                        dialog.error = Some(tf(
                            "Cannot open the file dialog ({err}); type the path instead.",
                            &[("err", &err)],
                        ));
                    }
                    // Cancelled, or the window went away.
                    Ok(Ok(None)) | Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn run_transfer(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Transfer(dialog)) = &mut self.dialog else {
            return;
        };
        let path = dialog.path.read(cx).text().trim().to_owned();
        let password = dialog.password.read(cx).text().to_owned();
        let problem = if path.is_empty() {
            Some(t("Enter the path of the file.").to_owned())
        } else if dialog.export && password.chars().count() < MIN_PASSWORD_CHARS {
            Some(tf(
                "The password must have at least {min} characters.",
                &[("min", &MIN_PASSWORD_CHARS)],
            ))
        } else if dialog.export && dialog.confirm.read(cx).text() != password {
            Some(t("The two passwords differ.").to_owned())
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
                            let mut text = tn(
                                "{count} connection exported",
                                "{count} connections exported",
                                report.profiles,
                                &[],
                            );
                            if include_secrets {
                                text.push_str(&tn(
                                    " with {count} saved password",
                                    " with {count} saved passwords",
                                    report.secrets,
                                    &[],
                                ));
                            }
                            text.push_str(t(". The archive cannot be opened without its password."));
                            state.notify_user(NoticeLevel::Info, text, cx);
                        }
                        Err(err) => state.notify_user(
                            NoticeLevel::Error,
                            tf("Export failed: {err}", &[("err", &err)]),
                            cx,
                        ),
                    },
                );
            } else {
                let password = (!password.expose().is_empty()).then_some(password);
                state.run_async(
                    cx,
                    async move { services.import_from(path, password).await },
                    |state, result, cx| match result {
                        Ok(report) => {
                            let mut text = tn(
                                "{count} connection imported",
                                "{count} connections imported",
                                report.imported,
                                &[],
                            );
                            if report.secrets > 0 {
                                text.push_str(&tn(
                                    ", {count} password saved",
                                    ", {count} passwords saved",
                                    report.secrets,
                                    &[],
                                ));
                            }
                            if report.secrets_not_saved > 0 {
                                text.push_str(&tn(
                                    ", {count} password could not be saved",
                                    ", {count} passwords could not be saved",
                                    report.secrets_not_saved,
                                    &[],
                                ));
                            }
                            if !report.rejected.is_empty() {
                                text.push_str(&tn(
                                    ", {count} invalid entry skipped",
                                    ", {count} invalid entries skipped",
                                    report.rejected.len(),
                                    &[],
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
                        Err(err) => state.notify_user(
                            NoticeLevel::Error,
                            tf("Import failed: {err}", &[("err", &err)]),
                            cx,
                        ),
                    },
                );
            }
        });
        cx.notify();
    }

    pub(super) fn render_transfer(&self, dialog: &TransferDialog, cx: &mut Context<Self>) -> AnyElement {
        let (title, hint, action) = if dialog.export {
            (
                t("Export connections"),
                t(
                    "Connections and groups are written to an archive encrypted with the password you choose. Keep it: the archive cannot be opened without it.",
                ),
                t("Export"),
            )
        } else {
            (
                t("Import connections"),
                t(
                    "Enter the password of the archive. JSON exports of earlier versions need none. Existing connections are never overwritten.",
                ),
                t("Import"),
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
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .child(div().flex_1().min_w(gpui::px(0.0)).child(dialog.path.clone()))
                    .child(
                        small_button("transfer-browse", t("Browse…"))
                            .debug_selector(|| "transfer-browse".into())
                            .on_click(cx.listener(|this, _, _, cx| this.browse_transfer_path(cx))),
                    ),
            )
            .child(dialog.password.clone());
        if dialog.export {
            body = body.child(dialog.confirm.clone()).child(
                checkbox(
                    "transfer-secrets",
                    t("Include the saved passwords"),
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
                body = body.child(hint_text(t(
                    "Anyone who has the archive and its password gets these passwords.",
                )));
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
                    button("transfer-cancel", t("Cancel"), false).on_click(cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    })),
                ),
        );
        plain_modal(title, body.into_any_element())
    }
}
