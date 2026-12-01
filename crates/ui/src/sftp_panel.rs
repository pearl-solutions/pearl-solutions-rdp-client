//! SFTP side panel of an SSH session: browse, download, upload.

use std::path::PathBuf;

use application::Services;
use domain::SessionId;
use gpui::{Context, Entity, SharedString, Window, div, prelude::*, px};
use sftp_engine::{Listing, join_remote, remote_parent};

use crate::text_input::{Submitted, TextInput};
use crate::theme;
use crate::widgets::{button, small_button};

/// SFTP browser.
pub struct SftpPanel {
    session: SessionId,
    services: Services,
    listing: Option<Listing>,
    loading: bool,
    message: Option<(bool, String)>,
    upload_path: Entity<TextInput>,
    _subscription: gpui::Subscription,
}

impl SftpPanel {
    /// Creates the panel and loads the home directory.
    pub fn new(session: SessionId, services: Services, cx: &mut Context<Self>) -> Self {
        let upload_path = cx.new(|cx| TextInput::new(cx, "Local file to upload (full path)"));
        let subscription = cx.subscribe(&upload_path, |this: &mut Self, _, _: &Submitted, cx| {
            this.upload(cx)
        });
        let mut panel = Self {
            session,
            services,
            listing: None,
            loading: false,
            message: None,
            upload_path,
            _subscription: subscription,
        };
        panel.load(None, cx);
        panel
    }

    fn run<T: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        fut: impl std::future::Future<Output = T> + Send + 'static,
        then: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        let handle = self.services.runtime().spawn(fut);
        cx.spawn(async move |this, cx| {
            if let Ok(result) = handle.await {
                let _ = this.update(cx, |panel, cx| {
                    then(panel, result, cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn load(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        self.loading = true;
        let services = self.services.clone();
        let session = self.session;
        self.run(
            cx,
            async move { services.sftp_list(session, path).await },
            |panel, result, _| {
                panel.loading = false;
                match result {
                    Ok(listing) => {
                        if listing.truncated {
                            panel.message = Some((false, "Listing truncated to 10000 entries.".into()));
                        }
                        panel.listing = Some(listing);
                    }
                    Err(err) => panel.message = Some((false, format!("SFTP: {err}"))),
                }
            },
        );
        cx.notify();
    }

    fn current_dir(&self) -> Option<String> {
        self.listing.as_ref().map(|l| l.path.clone())
    }

    fn download(&mut self, name: String, cx: &mut Context<Self>) {
        let Some(dir) = self.current_dir() else {
            return;
        };
        let services = self.services.clone();
        let session = self.session;
        let transfer = services.new_transfer_id();
        self.message = Some((true, format!("Downloading {name}…")));
        self.run(
            cx,
            async move { services.sftp_download(session, transfer, dir, name).await },
            |panel, result, _| {
                panel.message = Some(match result {
                    Ok(path) => (true, format!("Saved to {}", path.display())),
                    Err(err) => (false, format!("Download failed: {err}")),
                });
            },
        );
        cx.notify();
    }

    fn upload(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.current_dir() else {
            return;
        };
        let path = self.upload_path.read(cx).text().trim().to_owned();
        if path.is_empty() {
            return;
        }
        let services = self.services.clone();
        let session = self.session;
        let transfer = services.new_transfer_id();
        self.message = Some((true, "Uploading…".into()));
        self.run(
            cx,
            async move {
                services
                    .sftp_upload(session, transfer, PathBuf::from(path), dir)
                    .await
            },
            |panel, result, cx| match result {
                Ok(remote) => {
                    panel.message = Some((true, format!("Uploaded to {remote}")));
                    panel.upload_path.update(cx, |input, cx| input.clear(cx));
                    let dir = panel.current_dir();
                    panel.load(dir, cx);
                }
                Err(err) => panel.message = Some((false, format!("Upload failed: {err}"))),
            },
        );
        cx.notify();
    }
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

impl Render for SftpPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let path = self.current_dir().unwrap_or_else(|| "…".into());
        let mut list = div()
            .id(SharedString::from(format!("sftp-list-{}", self.session)))
            .flex()
            .flex_col()
            .flex_1()
            .overflow_y_scroll();
        if let Some(listing) = &self.listing {
            for (index, entry) in listing.entries.iter().enumerate() {
                let name = entry.name.clone();
                let is_dir = entry.is_dir;
                let label = if is_dir {
                    format!("📁 {name}")
                } else {
                    name.clone()
                };
                let row = div()
                    .id(("sftp-entry", index))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .mx_1()
                    .px_2()
                    .min_h(px(28.0))
                    .rounded_md()
                    .hover(|s| s.bg(theme::surface()))
                    .child(div().flex_1().min_w(px(0.0)).text_sm().truncate().child(label))
                    .child(if is_dir {
                        div().text_xs().text_color(theme::muted()).child("open")
                    } else {
                        div()
                            .text_xs()
                            .text_color(theme::muted())
                            .child(human_size(entry.size))
                    });
                let row = if is_dir {
                    let target = join_remote(&listing.path, &name).ok();
                    row.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(target) = target.clone() {
                            this.load(Some(target), cx);
                        }
                    }))
                } else {
                    row.child(
                        small_button(("sftp-dl", index), "Download")
                            .on_click(cx.listener(move |this, _, _, cx| this.download(name.clone(), cx))),
                    )
                };
                list = list.child(row);
            }
        }
        let parent = self.current_dir().map(|p| remote_parent(&p));
        let mut panel = div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(320.0))
            .h_full()
            .border_l_1()
            .border_color(theme::border())
            .bg(theme::panel())
            .text_color(theme::text())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_1()
                    .px_2()
                    .h(px(40.0))
                    .flex_none()
                    .items_center()
                    .border_b_1()
                    .border_color(theme::border())
                    .child(
                        small_button("sftp-up", "Up").on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(parent) = parent.clone() {
                                this.load(Some(parent), cx);
                            }
                        })),
                    )
                    .child(
                        small_button("sftp-refresh", "Refresh").on_click(cx.listener(|this, _, _, cx| {
                            let dir = this.current_dir();
                            this.load(dir, cx);
                        })),
                    )
                    .child(div().text_xs().text_color(theme::muted()).child(if self.loading {
                        "loading…".to_owned()
                    } else {
                        String::new()
                    })),
            )
            .child(
                div()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(theme::muted())
                    .truncate()
                    .child(path),
            )
            .child(list)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_2()
                    .border_t_1()
                    .border_color(theme::border())
                    .child(self.upload_path.clone())
                    .child(
                        button("sftp-upload", "Upload to this folder", true)
                            .on_click(cx.listener(|this, _, _, cx| this.upload(cx))),
                    ),
            );
        if let Some((ok, message)) = &self.message {
            panel = panel.child(
                div()
                    .p_2()
                    .text_xs()
                    .text_center()
                    .text_color(if *ok { theme::muted() } else { theme::danger() })
                    .child(message.clone()),
            );
        }
        panel
    }
}

#[cfg(test)]
mod tests {
    use super::human_size;

    #[test]
    fn sizes_are_human_readable() {
        assert_eq!(human_size(10), "10 B");
        assert_eq!(human_size(2048), "2.0 KiB");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 MiB");
    }
}
