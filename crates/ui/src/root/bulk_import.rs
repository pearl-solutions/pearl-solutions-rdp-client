//! Preview external connection files before committing a validated snapshot.

use std::ops::Range;
use std::path::PathBuf;

use application::import_export::bulk::{BulkPreview, PreviewRow, RowStatus};
use domain::{ConnectionOptions, Protocol};
use gpui::{AnyElement, AppContext, Context, Entity, PathPromptOptions, div, prelude::*, px, uniform_list};

use super::{Dialog, RootView, actions_row, plain_modal};
use crate::i18n::{t, t_key, tf, tn};
use crate::state::NoticeLevel;
use crate::text_input::TextInput;
use crate::theme;
use crate::widgets::{button, small_button, tooltip};

pub(crate) struct BulkImport {
    pub(crate) path: Entity<TextInput>,
    pub(crate) preview: Option<BulkPreview>,
    busy: bool,
    error: Option<String>,
}

impl RootView {
    pub(crate) fn open_bulk_import(&mut self, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        self.dialog = Some(Dialog::BulkImport(Box::new(BulkImport {
            path: cx.new(|cx| TextInput::new(cx, t_key("Path to one .rdp or .csv file"))),
            preview: None,
            busy: false,
            error: None,
        })));
        cx.notify();
    }

    fn browse_bulk_import(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::BulkImport(dialog)) = &mut self.dialog else {
            return;
        };
        if dialog.busy {
            return;
        }
        let target = dialog.path.entity_id();
        dialog.busy = true;
        cx.notify();
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let picked = paths.await;
            let _ = this.update(cx, |this, cx| {
                let Some(Dialog::BulkImport(dialog)) = &mut this.dialog else {
                    return;
                };
                if dialog.path.entity_id() != target {
                    return;
                }
                dialog.busy = false;
                match picked {
                    Ok(Ok(Some(paths))) => this.preview_bulk_files(paths, cx),
                    Ok(Err(_)) => {
                        dialog.error = Some(t("Cannot open the file picker. Enter one path instead.").into())
                    }
                    Ok(Ok(None)) | Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn preview_bulk_files(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(Dialog::BulkImport(dialog)) = &mut self.dialog else {
            return;
        };
        if dialog.busy {
            return;
        }
        let target = dialog.path.entity_id();
        dialog.preview = None;
        dialog.error = None;
        dialog.busy = true;
        let root = cx.entity().downgrade();
        self.state.update(cx, |state, cx| {
            let services = state.services.clone();
            state.run_async(
                cx,
                async move { services.preview_bulk_import(paths).await },
                move |_, result, cx| {
                    let _ = root.update(cx, |root, cx| {
                        let Some(Dialog::BulkImport(dialog)) = &mut root.dialog else {
                            return;
                        };
                        // A cancelled preview cannot populate a later dialog.
                        if dialog.path.entity_id() != target {
                            return;
                        }
                        dialog.busy = false;
                        match result {
                            Ok(preview) => dialog.preview = Some(preview),
                            Err(err) => dialog.error = Some(err.to_string()),
                        }
                        cx.notify();
                    });
                },
            );
        });
        cx.notify();
    }

    fn commit_bulk_import(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::BulkImport(dialog)) = &mut self.dialog else {
            return;
        };
        if dialog.busy {
            return;
        }
        let Some(preview) = dialog.preview.take_if(|p| p.ready() > 0) else {
            return;
        };
        self.dialog = None;
        let ready = preview.ready();
        self.state.update(cx, |state, cx| {
            let services = state.services.clone();
            state.run_async(
                cx,
                async move { services.import_bulk(preview).await },
                move |state, result, cx| match result {
                    Ok(count) => {
                        let mut text = tn(
                            "Imported {count} connection.",
                            "Imported {count} connections.",
                            count,
                            &[],
                        );
                        if count < ready {
                            text.push_str(&tn(
                                " Skipped {count} new duplicate.",
                                " Skipped {count} new duplicates.",
                                ready - count,
                                &[],
                            ));
                        }
                        state.notify_user(NoticeLevel::Info, text, cx);
                        state.reload_catalog(cx);
                    }
                    Err(_) => state.notify_user(
                        NoticeLevel::Error,
                        t("Could not save this batch. No connections were added."),
                        cx,
                    ),
                },
            );
        });
        cx.notify();
    }

    pub(super) fn render_bulk_import(&self, dialog: &BulkImport, cx: &mut Context<Self>) -> AnyElement {
        let mut body = div().flex().flex_col().gap_2();
        let mut actions = actions_row();
        if dialog.busy {
            body = body.child(div().text_center().text_sm().child(t("Waiting for files…")));
        } else {
            if let Some(preview) = &dialog.preview {
                let count = preview.rows().len();
                let ready = preview.ready();
                let duplicates = preview.duplicates();
                body = body.child(div().text_sm().text_center().child(tf(
                    "{ready} new  ·  {duplicates} duplicate  ·  {invalid} invalid",
                    &[
                        ("ready", &ready),
                        ("duplicates", &duplicates),
                        ("invalid", &(count - ready - duplicates)),
                    ],
                )));
                body = body.child(
                    uniform_list(
                        "bulk-rows",
                        count,
                        cx.processor(|this, range: Range<usize>, _, _| {
                            let Some(Dialog::BulkImport(dialog)) = &this.dialog else {
                                return Vec::new();
                            };
                            let Some(preview) = &dialog.preview else {
                                return Vec::new();
                            };
                            range
                                .filter_map(|i| preview.rows().get(i).map(|row| preview_row(i, row)))
                                .collect::<Vec<_>>()
                        }),
                    )
                    .h(px(46.0 * count.min(5) as f32)),
                );
                body = body.child(hint(t(
                    "Only new connections will be saved. No connections will open.",
                )));
                if ready > 0 {
                    actions = actions.child(
                        button("bulk-confirm", tf("Import {count}", &[("count", &ready)]), true)
                            .debug_selector(|| "bulk-confirm".into())
                            .on_click(cx.listener(|this, _, _, cx| this.commit_bulk_import(cx))),
                    );
                }
            } else {
                body = body
                    .child(hint(t("Choose one or more .rdp or UTF-8 CSV files. Up to 128 files, 2 MiB total and 5,000 connections. Remove all passwords first.")))
                    .child(hint(t("CSV requires host. Optional columns are name, port, username, domain and protocol (RDP by default, SSH or FTPS).")))
                    .child(div().flex().items_center().gap_2()
                        .child(div().flex_1().min_w(px(0.)).child(dialog.path.clone()))
                        .child(small_button("bulk-preview", t("Preview"))
                            .debug_selector(|| "bulk-preview".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                let Some(Dialog::BulkImport(dialog)) = &this.dialog else { return };
                                let path = PathBuf::from(dialog.path.read(cx).text().trim());
                                this.preview_bulk_files(vec![path], cx);
                            }))));
            }
            body = body.child(hint(t("RDP imports keep audio, clipboard and graphics off. Gateway and command settings are ignored.")));
            actions = actions.child(
                button("bulk-browse", t("Choose files…"), dialog.preview.is_none())
                    .on_click(cx.listener(|this, _, _, cx| this.browse_bulk_import(cx))),
            );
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
        actions = actions.child(
            button("bulk-cancel", t("Cancel"), false)
                .debug_selector(|| "bulk-cancel".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.dialog = None;
                    cx.notify();
                })),
        );
        plain_modal(
            t("Import RDP and CSV files"),
            body.child(actions).into_any_element(),
        )
    }
}

fn hint(text: &'static str) -> gpui::Div {
    div()
        .text_xs()
        .text_color(theme::muted())
        .text_center()
        .child(text)
}

fn preview_row(index: usize, row: &PreviewRow) -> gpui::Div {
    let source = match row.line {
        Some(line) => tf(
            "File {file} · row {line}",
            &[("file", &row.file), ("line", &line)],
        ),
        None => tf("File {file}", &[("file", &row.file)]),
    };
    let (label, color, detail) = match &row.status {
        RowStatus::Invalid(reason) => (t("Invalid"), theme::danger(), reason.clone()),
        RowStatus::Ready(profile) | RowStatus::Duplicate(profile) => {
            let (label, color) = if matches!(row.status, RowStatus::Ready(_)) {
                (t("New"), theme::success())
            } else {
                (t("import row|Duplicate"), theme::warning())
            };
            let protocol = match profile.protocol() {
                Protocol::Ftp => "FTPS".to_owned(),
                protocol => protocol.to_string(),
            };
            let mut detail = tf(
                "{protocol} · {name} · {host} · port {port}",
                &[
                    ("protocol", &protocol),
                    ("name", &profile.name),
                    ("host", &profile.host),
                    ("port", &profile.port),
                ],
            );
            if let ConnectionOptions::Rdp(rdp) = &profile.options
                && let Some(domain) = &rdp.domain
            {
                detail.push_str(&format!(" · {domain}\\{}", profile.username));
            } else if !profile.username.is_empty() {
                detail.push_str(&format!(" · {}", profile.username));
            }
            (label, color, detail)
        }
    };
    div()
        .flex()
        .flex_col()
        .h(px(46.))
        .px_2()
        .justify_center()
        .child(
            div()
                .text_xs()
                .text_color(color)
                .child(format!("{source} · {label}")),
        )
        .child(
            div()
                .id(("bulk-detail", index))
                .text_sm()
                .truncate()
                .tooltip(tooltip(detail.clone()))
                .child(detail),
        )
}
