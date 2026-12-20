//! Credentials dialog: asked before a connection, and asked again when a
//! session failed because its credentials were refused or unusable.
//!
//! After a refusal the same secret is never sent again: "Reconnect" goes
//! through this dialog, and nothing is sent until the user submits it (no
//! automatic retry, ADR 0008; repeated failures can lock an account). The
//! dialog opens by itself at most once per failure, and only over the
//! failed session; otherwise the banner of the session offers it.

use application::{AppError, ConnectCredentials, CredentialNeed, CredentialRetry};
use domain::{ConnectionProfile, FailureKind, SecretString, SessionFailure, SessionId, SessionStatus};
use gpui::{AnyElement, AppContext, Context, Entity, Subscription, div, prelude::*};

use super::{Dialog, RootView, actions_row, plain_modal};
use crate::i18n::{t, t_key, tf};
use crate::state::{NoticeLevel, ReconnectAction};
use crate::text_input::{Submitted, TextInput};
use crate::theme;
use crate::widgets::{button, checkbox};

/// The failed session a credentials dialog connects again.
pub(crate) struct RetryPrompt {
    pub(crate) session: SessionId,
    failure: SessionFailure,
    /// The connection still exists, so its secret can be saved.
    can_save: bool,
    /// Set when the saved password was not refused but could not be read: the
    /// user name it belongs to. An empty field then tries it again.
    saved_for: Option<String>,
    /// What is missing in the form.
    pub(crate) error: Option<String>,
}

/// Label of the button that asks for new credentials.
pub(super) fn ask_label(need: CredentialNeed) -> &'static str {
    match need {
        CredentialNeed::KeyPassphrase => t("Enter passphrase…"),
        _ => t("Enter password…"),
    }
}

impl RootView {
    /// Asks for what is missing to connect `profile`.
    pub(super) fn ask_credentials(
        &mut self,
        profile: ConnectionProfile,
        need: CredentialNeed,
        files: bool,
        cx: &mut Context<Self>,
    ) {
        let username = profile.username.clone();
        self.open_credentials(profile, need, username, false, None, cx);
        if let Some(Dialog::Credentials {
            files: open_files, ..
        }) = &mut self.dialog
        {
            *open_files = files;
        }
    }

    /// Asks again for the credentials of `session`. Never replaces another
    /// dialog.
    fn ask_credentials_again(&mut self, session: SessionId, retry: CredentialRetry, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        let current = self
            .state
            .read(cx)
            .catalog
            .profiles
            .iter()
            .find(|p| p.id == retry.profile.id);
        let saved = current.map(|p| p.has_saved_secret);
        let can_use_saved = current.is_some_and(|p| retry.can_use_saved_of(p));
        let prompt = RetryPrompt {
            session,
            failure: retry.failure,
            can_save: saved.is_some(),
            saved_for: can_use_saved.then(|| retry.username.trim().to_owned()),
            error: None,
        };
        self.session_menu = None;
        self.profile_menu = None;
        self.keys_menu = None;
        self.focus_credentials = true;
        self.credentials_unasked = false;
        // A saved secret that was refused is replaced, unless the user
        // unticks the box.
        let remember = saved.unwrap_or(false);
        self.open_credentials(
            retry.profile,
            retry.need,
            retry.username,
            remember,
            Some(prompt),
            cx,
        );
    }

    fn open_credentials(
        &mut self,
        profile: ConnectionProfile,
        need: CredentialNeed,
        username: String,
        remember: bool,
        retry: Option<RetryPrompt>,
        cx: &mut Context<Self>,
    ) {
        if let Some(Dialog::Credentials { secret, .. }) = &self.dialog {
            secret.update(cx, |input, cx| input.clear(cx));
        }
        let username = cx.new(|cx| TextInput::new(cx, t_key("User name")).with_text(username));
        let placeholder = if need == CredentialNeed::KeyPassphrase {
            t_key("Key passphrase")
        } else {
            t_key("Password")
        };
        let secret = cx.new(|cx| TextInput::new(cx, placeholder).masked());
        let submit_on_enter = |input: &Entity<TextInput>, cx: &mut Context<Self>| -> Subscription {
            cx.subscribe(input, |this: &mut Self, _, _: &Submitted, cx| {
                this.submit_credentials(cx);
            })
        };
        let mut submit = vec![submit_on_enter(&secret, cx)];
        if retry.is_some() {
            submit.push(submit_on_enter(&username, cx));
        }
        self.dialog = Some(Dialog::Credentials {
            profile: Box::new(profile),
            need,
            username,
            secret,
            remember,
            retry,
            files: false,
            _submit: submit,
        });
        cx.notify();
    }

    pub(crate) fn submit_credentials(&mut self, cx: &mut Context<Self>) {
        if matches!(&self.dialog, Some(Dialog::Credentials { retry: Some(_), .. })) {
            self.submit_credentials_again(cx);
            return;
        }
        let Some(Dialog::Credentials {
            profile,
            need,
            username,
            secret,
            remember,
            files,
            ..
        }) = self.dialog.take()
        else {
            return;
        };
        let typed_secret = secret.read(cx).text().to_owned();
        secret.update(cx, |input, cx| input.clear(cx));
        let user = username.read(cx).text().trim().to_owned();
        let credentials = ConnectCredentials {
            username: (need == CredentialNeed::UsernameAndPassword).then_some(user),
            secret: (!typed_secret.is_empty()).then(|| SecretString::new(typed_secret)),
            remember,
        };
        self.do_connect(*profile, credentials, files, cx);
        cx.notify();
    }

    /// Connects the failed session again with what was typed. An incomplete
    /// form stays open and sends nothing.
    fn submit_credentials_again(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Credentials {
            need,
            username,
            secret,
            remember,
            retry: Some(retry),
            ..
        }) = &mut self.dialog
        else {
            return;
        };
        let asks_user = *need == CredentialNeed::UsernameAndPassword;
        let user = username.read(cx).text().trim().to_owned();
        let typed_secret = SecretString::new(secret.read(cx).text().to_owned());
        if asks_user && user.is_empty() {
            retry.error = Some(t("Enter the user name.").to_owned());
            cx.notify();
            return;
        }
        if typed_secret.is_empty()
            && let Some(saved_for) = &retry.saved_for
            && user == *saved_for
        {
            // Nothing was refused: the keychain is read again.
            let session = retry.session;
            let result = self.state.read(cx).services.sessions().reconnect(session);
            self.close_credentials(cx);
            if let Err(err) = result {
                self.state.update(cx, |s, cx| {
                    s.notify_user(
                        NoticeLevel::Error,
                        tf("Cannot reconnect: {err}", &[("err", &err)]),
                        cx,
                    )
                });
            }
            return;
        }
        if typed_secret.is_empty() {
            retry.error = Some(
                match need {
                    CredentialNeed::KeyPassphrase => t("Enter the passphrase."),
                    _ => t("Enter the password."),
                }
                .to_owned(),
            );
            self.focus_credentials = true;
            cx.notify();
            return;
        }
        secret.update(cx, |input, cx| input.clear(cx));
        let credentials = ConnectCredentials {
            username: asks_user.then_some(user),
            secret: Some(typed_secret),
            remember: *remember && retry.can_save,
        };
        let session = retry.session;
        match self.state.read(cx).services.reconnect_with(session, credentials) {
            Ok(()) => self.close_credentials(cx),
            // The user name is not valid: let the user correct it.
            Err(AppError::Validation(err)) => {
                retry.error = Some(err.to_string());
                cx.notify();
            }
            Err(err) => {
                self.close_credentials(cx);
                self.state.update(cx, |s, cx| {
                    s.notify_user(
                        NoticeLevel::Error,
                        tf("Cannot reconnect: {err}", &[("err", &err)]),
                        cx,
                    )
                });
            }
        }
    }

    /// Closes the credentials dialog, forgets what was typed and lets the
    /// next queued connection start. A failed session stays as it is.
    pub(crate) fn close_credentials(&mut self, cx: &mut Context<Self>) {
        match self.dialog.take() {
            Some(Dialog::Credentials { secret, retry, .. }) => {
                secret.update(cx, |input, cx| input.clear(cx));
                if retry.is_some() {
                    // Not a step of the connection queue.
                    self.focus_active = true;
                    self.advance_connect_queue(cx);
                } else {
                    self.connect_step_done(cx);
                }
            }
            other => self.dialog = other,
        }
        cx.notify();
    }

    /// Reconnects a session (explicit user action), asking for credentials
    /// first when the previous ones were refused.
    pub(crate) fn reconnect_session(&mut self, id: SessionId, cx: &mut Context<Self>) {
        match self.state.read(cx).reconnect_action(id) {
            Some(ReconnectAction::AskCredentials(retry)) => self.ask_credentials_again(id, *retry, cx),
            Some(ReconnectAction::Reconnect) => {
                let result = self.state.read(cx).services.sessions().reconnect(id);
                if let Err(err) = result {
                    self.state
                        .update(cx, |s, cx| s.notify_user(NoticeLevel::Error, err.to_string(), cx));
                }
            }
            None => {}
        }
    }

    /// Follows the sessions: closes the dialog of a session that is no
    /// longer failed, and opens the dialog of a session that just failed in
    /// this window when nothing else is in progress.
    pub(super) fn follow_credentials(&mut self, cx: &mut Context<Self>) {
        if let Some(Dialog::Credentials {
            retry: Some(retry), ..
        }) = &self.dialog
        {
            let state = self.state.read(cx);
            let status = state.session(retry.session).map(|s| &s.snapshot.status);
            if !matches!(status, Some(SessionStatus::Failed(_))) {
                self.close_credentials(cx);
            }
        }
        let Some(session) = self
            .state
            .read(cx)
            .pending_credentials
            .filter(|(window, _)| *window == self.window_id)
            .map(|(_, session)| session)
        else {
            return;
        };
        // Only one chance per failure: the banner stays.
        self.state.update(cx, |s, _| s.pending_credentials = None);
        let state = self.state.read(cx);
        let busy = self.dialog.is_some()
            || self.editor.is_some()
            || !state.prompts.is_empty()
            || self.queue_busy
            || !self.connect_queue.is_empty();
        if busy || state.active_session(self.window_id) != Some(session) {
            return;
        }
        if let Some(ReconnectAction::AskCredentials(retry)) = state.reconnect_action(session) {
            self.ask_credentials_again(session, *retry, cx);
            self.credentials_unasked = true;
        }
    }

    pub(super) fn render_credentials(&self, dialog: &Dialog, cx: &mut Context<Self>) -> AnyElement {
        let Dialog::Credentials {
            profile,
            need,
            username,
            secret,
            remember,
            retry,
            ..
        } = dialog
        else {
            return div().into_any_element();
        };
        let mut body = div().flex().flex_col().gap_2().child(
            div()
                .text_sm()
                .text_center()
                .text_color(theme::muted())
                .child(format!("{} ({})", profile.name, profile.host)),
        );
        let refused = retry
            .as_ref()
            .is_some_and(|r| r.failure.kind == FailureKind::Authentication);
        if let Some(retry) = retry {
            // Always the failure itself: it may come from the key file or
            // from the keychain, not from the server.
            body = body.child(
                div()
                    .text_sm()
                    .text_center()
                    .text_color(theme::danger())
                    .child(retry.failure.to_string()),
            );
            if refused {
                body = body.child(
                    div()
                        .text_xs()
                        .text_center()
                        .text_color(theme::muted())
                        .child(
                            t("Check the user name and the password. A locked or expired account is refused the same way."),
                        ),
                );
            }
        }
        if *need == CredentialNeed::UsernameAndPassword {
            body = body.child(username.clone());
        }
        body = body.child(secret.clone());
        if retry.as_ref().is_some_and(|r| r.saved_for.is_some()) {
            body = body.child(
                div()
                    .text_xs()
                    .text_center()
                    .text_color(theme::muted())
                    .child(t("Leave the password empty to try the saved one again.")),
            );
        }
        if let Some(error) = retry.as_ref().and_then(|r| r.error.clone()) {
            body = body.child(
                div()
                    .text_xs()
                    .text_center()
                    .text_color(theme::danger())
                    .child(error),
            );
        }
        if retry.as_ref().is_none_or(|r| r.can_save) {
            let remember_label = if *need == CredentialNeed::KeyPassphrase {
                t("Save the passphrase in the system keychain")
            } else {
                t("Save the password in the system keychain")
            };
            body = body.child(
                checkbox("remember", remember_label, *remember).on_click(cx.listener(|this, _, _, cx| {
                    if let Some(Dialog::Credentials { remember, .. }) = &mut this.dialog {
                        *remember = !*remember;
                    }
                    cx.notify();
                })),
            );
        }
        let connect = if retry.is_some() {
            t("Reconnect")
        } else {
            t("Connect")
        };
        body = body.child(
            actions_row()
                .child(
                    button("cred-connect", connect, true)
                        .on_click(cx.listener(|this, _, _, cx| this.submit_credentials(cx))),
                )
                .child(
                    button("cred-cancel", t("Cancel"), false)
                        .debug_selector(|| "cred-cancel".into())
                        .on_click(cx.listener(|this, _, _, cx| this.close_credentials(cx))),
                ),
        );
        let title = if refused {
            t("Credentials refused")
        } else {
            t("Credentials")
        };
        plain_modal(title, body.into_any_element())
    }
}
