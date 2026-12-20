//! Profile creation and editing form.

use std::path::PathBuf;

use application::{DetectedShell, SecretUpdate};
use domain::{
    ConnectionGroup, ConnectionOptions, ConnectionProfile, FtpOptions, FtpSecurity, GroupId, LocalShell,
    LocalTerminalOptions, ProfileColor, ProfileDetails, ProfileDraft, ProfileId, Protocol, RdpGateway,
    RdpOptions, RdpSecurityMode, SecretString, SshAuthMethod, SshOptions,
};
use gpui::{
    App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    SharedString, Subscription, Window, div, prelude::*, px,
};

use crate::i18n::{color_name, t, t_key, tf};
use crate::state::{AppState, NoticeLevel, spawn_then};
use crate::text_input::{Submitted, TextInput};
use crate::theme;
use crate::widgets::{button, checkbox, chip, danger_button, field, tooltip};

/// Events emitted by the editor.
pub enum EditorEvent {
    /// The editor should close.
    Close,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AuthChoice {
    Password,
    Key,
    /// Keys of the local SSH agent: no secret is asked or saved (ADR 0020).
    Agent,
}

/// Shown instead of the secret field for SSH agent authentication.
const AGENT_NOTE: &str = t_key(
    "Keys are offered by the running SSH agent (SSH_AUTH_SOCK, the Windows \
     OpenSSH agent or Pageant); nothing is saved. Agent forwarding is never enabled.",
);

/// Shown under the FTP security chips while plain FTP is selected (ADR 0022).
pub(crate) const PLAIN_FTP_WARNING: &str = t_key(
    "Plain FTP is not encrypted: the user name, the password \
     and the files travel in clear text. Anyone on the network path can read or change them. Use it \
     only when the server offers no FTPS.",
);
/// Shown under the FTP security chips while FTPS is selected.
const FTPS_NOTE: &str = t_key(
    "The server's certificate is always verified. If the server refuses TLS, the \
     connection fails: it never falls back to plain FTP.",
);

/// Shown under the shell choice of a local terminal (ADR 0025).
const LOCAL_NOTE: &str = t_key(
    "The program runs on this computer, with your account's rights, in a new tab. \
     Imports from a file keep only the default shell and WSL.",
);
/// Shown under the custom command fields.
const CUSTOM_COMMAND_NOTE: &str = t_key("Arguments are separated by spaces; quotes are not interpreted.");

/// Splits the arguments field of a custom command on whitespace.
// shortcut: no quoting, so an argument cannot contain a space; add a
// parser if users need one.
fn split_args(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_owned).collect()
}

/// Opt-in RDP channels shown as checkboxes (all off unless the user ticks
/// them, ADR 0012).
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(crate) struct RdpChannelChoice {
    pub(crate) graphics_pipeline: bool,
    pub(crate) audio: bool,
    pub(crate) clipboard: bool,
    /// Only effective (and only shown as ticked) with `clipboard`.
    pub(crate) clipboard_files: bool,
}

impl RdpChannelChoice {
    fn from_options(options: &RdpOptions) -> Self {
        Self {
            graphics_pipeline: options.graphics_pipeline,
            audio: options.audio,
            clipboard: options.clipboard,
            clipboard_files: options.clipboard && options.clipboard_files,
        }
    }

    fn apply(self, options: &mut RdpOptions) {
        options.graphics_pipeline = self.graphics_pipeline;
        options.audio = self.audio;
        options.clipboard = self.clipboard;
        options.clipboard_files = self.clipboard && self.clipboard_files;
    }
}

/// Checkbox labels and one-line descriptions of the opt-in RDP channels.
const RDP_GRAPHICS_LABEL: &str = t_key("Graphics pipeline (RDP 8+)");
const RDP_GRAPHICS_NOTE: &str = t_key(
    "Lets the server use its modern graphics codecs when it offers them; decoded in software, no H.264.",
);
const RDP_AUDIO_LABEL: &str = t_key("Play remote audio on this computer");
const RDP_AUDIO_NOTE: &str = t_key(
    "Sound from the remote session plays here. Microphone, drives, printers and other devices are not shared.",
);
const RDP_CLIPBOARD_LABEL: &str = t_key("Share clipboard text");
const RDP_CLIPBOARD_NOTE: &str = t_key(
    "Text (up to 1 MiB), in both directions. Text you copy here is made \
     available to the server when you return to this session. Images are not shared.",
);
const RDP_FILES_LABEL: &str = t_key("Copy and paste files");
const RDP_FILES_NOTE: &str = t_key(
    "Files you copy here or drop on the session can be pasted on the server; \
     files copied there can be saved here. Needs clipboard text sharing.",
);

/// Gateway section texts (ADR 0024).
const RDP_GATEWAY_LABEL: &str = t_key("Connect through an RD Gateway");
const RDP_GATEWAY_NOTE: &str = t_key(
    "The connection goes through the gateway over HTTPS. Its certificate is \
     verified like the server's.",
);
const RDP_GATEWAY_SAME_LABEL: &str = t_key("Use the same credentials as the session");
const RDP_GATEWAY_SAME_NOTE: &str = t_key(
    "Otherwise the gateway has its own user name (user@domain for a domain \
     account) and password.",
);

/// Profile editor.
pub struct ProfileEditor {
    state: Entity<AppState>,
    editing: Option<ConnectionProfile>,
    protocol: Protocol,
    auth: AuthChoice,
    security: RdpSecurityMode,
    rdp_channels: RdpChannelChoice,
    /// The profile connects through an RD Gateway.
    pub(crate) gateway_enabled: bool,
    /// The gateway uses the session's credentials.
    pub(crate) gateway_same_credentials: bool,
    pub(crate) ftp_security: FtpSecurity,
    forget_secret: bool,
    confirm_delete: bool,
    pub(crate) error: Option<String>,
    saving: bool,
    pub(crate) name: Entity<TextInput>,
    pub(crate) host: Entity<TextInput>,
    pub(crate) port: Entity<TextInput>,
    pub(crate) username: Entity<TextInput>,
    group: Entity<TextInput>,
    tags: Entity<TextInput>,
    favorite: bool,
    color: Option<ProfileColor>,
    pub(crate) notes: Entity<TextInput>,
    pub(crate) secret: Entity<TextInput>,
    key_path: Entity<TextInput>,
    term: Entity<TextInput>,
    scrollback: Entity<TextInput>,
    timeout: Entity<TextInput>,
    keepalive: Entity<TextInput>,
    width: Entity<TextInput>,
    height: Entity<TextInput>,
    domain: Entity<TextInput>,
    pub(crate) gateway_host: Entity<TextInput>,
    pub(crate) gateway_port: Entity<TextInput>,
    pub(crate) gateway_username: Entity<TextInput>,
    pub(crate) gateway_secret: Entity<TextInput>,
    pub(crate) start_dir: Entity<TextInput>,
    /// Local terminal: the custom command is chosen (`program`, `args`)
    /// rather than `local_shell`.
    pub(crate) local_custom: bool,
    /// Local terminal: the default shell or a detected one.
    pub(crate) local_shell: LocalShell,
    /// Shells found on this computer (`None` until they are found).
    pub(crate) shells: Option<Vec<DetectedShell>>,
    shells_requested: bool,
    pub(crate) program: Entity<TextInput>,
    pub(crate) args: Entity<TextInput>,
    pub(crate) working_dir: Entity<TextInput>,
    /// Receives Escape when no field has the focus.
    pub(crate) focus_handle: FocusHandle,
    /// The name field takes the focus at the first render.
    focus_name: bool,
    /// Enter in any field saves the form.
    _submits: Vec<Subscription>,
}

impl EventEmitter<EditorEvent> for ProfileEditor {}

fn input(cx: &mut App, placeholder: &'static str, text: impl Into<SharedString>) -> Entity<TextInput> {
    let text = text.into();
    cx.new(|cx| TextInput::new(cx, placeholder).with_text(text))
}

impl ProfileEditor {
    /// Editor for a new profile, optionally placed in `group`.
    pub fn new_profile(
        state: Entity<AppState>,
        protocol: Protocol,
        group: Option<GroupId>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut draft = ProfileDraft::new(protocol);
        draft.group_id = group;
        Self::build(state, None, draft, cx)
    }

    /// Editor for an existing profile.
    pub fn edit(state: Entity<AppState>, profile: ConnectionProfile, cx: &mut Context<Self>) -> Self {
        let draft = profile.to_draft();
        Self::build(state, Some(profile), draft, cx)
    }

    fn build(
        state: Entity<AppState>,
        editing: Option<ConnectionProfile>,
        draft: ProfileDraft,
        cx: &mut Context<Self>,
    ) -> Self {
        let protocol = draft.options.protocol();
        let details = editing
            .as_ref()
            .and_then(|profile| state.read(cx).catalog.details.get(&profile.id))
            .cloned()
            .unwrap_or_default();
        let group_name = draft
            .group_id
            .and_then(|id| state.read(cx).catalog.groups.iter().find(|g| g.id == id))
            .map(|g| g.name.clone())
            .unwrap_or_default();
        let (ssh, rdp, ftp) = match &draft.options {
            ConnectionOptions::Ssh(o) => (o.clone(), RdpOptions::default(), FtpOptions::default()),
            ConnectionOptions::Rdp(o) => (SshOptions::default(), o.clone(), FtpOptions::default()),
            ConnectionOptions::Ftp(o) => (SshOptions::default(), RdpOptions::default(), o.clone()),
            ConnectionOptions::Local(_) => (
                SshOptions::default(),
                RdpOptions::default(),
                FtpOptions::default(),
            ),
        };
        let local = match &draft.options {
            ConnectionOptions::Local(o) => o.clone(),
            _ => LocalTerminalOptions::default(),
        };
        let (local_custom, local_shell, program, args) = match &local.shell {
            LocalShell::Program { program, args } => {
                (true, LocalShell::Default, program.clone(), args.join(" "))
            }
            other => (false, other.clone(), String::new(), String::new()),
        };
        let (auth, key_path) = match &ssh.auth {
            SshAuthMethod::Password => (AuthChoice::Password, String::new()),
            SshAuthMethod::PublicKey { key_path } => (AuthChoice::Key, key_path.display().to_string()),
            SshAuthMethod::Agent => (AuthChoice::Agent, String::new()),
        };
        let mut editor = Self {
            name: input(cx, t_key("Display name"), draft.name.clone()),
            host: input(cx, t_key("host.example or 192.0.2.10"), draft.host.clone()),
            port: input(cx, t_key("Port"), draft.port.to_string()),
            username: input(cx, t_key("User name"), draft.username.clone()),
            group: input(cx, t_key("Group (optional)"), group_name),
            tags: input(cx, t_key("Tags, comma separated"), draft.tags.join(", ")),
            favorite: details.favorite,
            color: details.color,
            notes: input(
                cx,
                t_key("Optional. Keep passwords and other secrets out of notes."),
                details.notes,
            ),
            secret: cx.new(|cx| TextInput::new(cx, t_key("Leave empty to keep / not save")).masked()),
            key_path: input(cx, "/home/me/.ssh/id_ed25519", key_path),
            term: input(cx, "TERM", ssh.term.clone()),
            scrollback: input(
                cx,
                t_key("Lines"),
                match protocol {
                    Protocol::Local => local.scrollback_lines,
                    _ => ssh.scrollback_lines,
                }
                .to_string(),
            ),
            timeout: input(
                cx,
                t_key("Seconds"),
                match protocol {
                    // A local terminal has no timeout: the field is hidden.
                    Protocol::Ssh | Protocol::Local => ssh.connect_timeout_secs.to_string(),
                    Protocol::Rdp => rdp.connect_timeout_secs.to_string(),
                    Protocol::Ftp => ftp.connect_timeout_secs.to_string(),
                },
            ),
            keepalive: input(
                cx,
                t_key("Seconds (0 = off)"),
                ssh.keepalive_interval_secs.to_string(),
            ),
            width: input(cx, t_key("Width"), rdp.width.to_string()),
            height: input(cx, t_key("Height"), rdp.height.to_string()),
            domain: input(
                cx,
                t_key("Domain (optional)"),
                rdp.domain.clone().unwrap_or_default(),
            ),
            gateway_host: input(
                cx,
                "gateway.example",
                rdp.gateway.as_ref().map(|g| g.host.clone()).unwrap_or_default(),
            ),
            gateway_port: input(
                cx,
                t_key("Port"),
                rdp.gateway
                    .as_ref()
                    .map_or(RdpGateway::DEFAULT_PORT, |g| g.port)
                    .to_string(),
            ),
            gateway_username: input(
                cx,
                t_key("Gateway user name"),
                rdp.gateway
                    .as_ref()
                    .map(|g| g.username.clone())
                    .unwrap_or_default(),
            ),
            gateway_secret: cx.new(|cx| TextInput::new(cx, t_key("Required unless already saved")).masked()),
            start_dir: input(
                cx,
                t_key("/ (optional, the server's folder when empty)"),
                ftp.start_dir.clone().unwrap_or_default(),
            ),
            local_custom,
            local_shell,
            shells: None,
            shells_requested: false,
            program: input(cx, t_key("pwsh.exe or /usr/local/bin/fish"), program),
            args: input(cx, t_key("-NoLogo (optional)"), args),
            working_dir: input(
                cx,
                t_key("Start folder (optional)"),
                local.working_dir.clone().unwrap_or_default(),
            ),
            state,
            editing,
            protocol,
            auth,
            security: rdp.security,
            rdp_channels: RdpChannelChoice::from_options(&rdp),
            gateway_enabled: rdp.gateway.is_some(),
            gateway_same_credentials: rdp.gateway.as_ref().is_none_or(|g| g.use_session_credentials),
            ftp_security: ftp.security,
            forget_secret: false,
            confirm_delete: false,
            error: None,
            saving: false,
            focus_handle: cx.focus_handle(),
            focus_name: true,
            _submits: Vec::new(),
        };
        let fields = [
            &editor.name,
            &editor.host,
            &editor.port,
            &editor.username,
            &editor.group,
            &editor.tags,
            &editor.notes,
            &editor.secret,
            &editor.key_path,
            &editor.term,
            &editor.scrollback,
            &editor.timeout,
            &editor.keepalive,
            &editor.width,
            &editor.height,
            &editor.domain,
            &editor.gateway_host,
            &editor.gateway_port,
            &editor.gateway_username,
            &editor.gateway_secret,
            &editor.start_dir,
            &editor.program,
            &editor.args,
            &editor.working_dir,
        ]
        .map(Entity::clone);
        editor._submits = fields
            .iter()
            .map(|field| cx.subscribe(field, |this: &mut Self, _, _: &Submitted, cx| this.save(cx)))
            .collect();
        if protocol == Protocol::Local {
            editor.load_shells(cx);
        }
        editor
    }

    /// Looks for the shells of this computer once, off the UI thread.
    fn load_shells(&mut self, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.shells_requested, true) {
            return;
        }
        let services = self.state.read(cx).services.clone();
        let detect = services.clone();
        spawn_then(
            &services,
            cx,
            async move { detect.detect_shells().await },
            |editor: &mut Self, shells, cx| {
                // A custom command that is a detected shell is shown as it.
                if editor.local_custom {
                    let typed = LocalShell::Program {
                        program: editor.text(&editor.program, cx),
                        args: split_args(&editor.text(&editor.args, cx)),
                    };
                    if shells.iter().any(|s| s.shell == typed) {
                        editor.local_custom = false;
                        editor.local_shell = typed;
                    }
                }
                editor.shells = Some(shells);
            },
        );
    }

    fn text(&self, input: &Entity<TextInput>, cx: &App) -> String {
        input.read(cx).text().trim().to_owned()
    }

    fn number<T: std::str::FromStr>(
        &self,
        input: &Entity<TextInput>,
        what: &str,
        cx: &App,
    ) -> Result<T, String> {
        self.text(input, cx)
            .parse::<T>()
            .map_err(|_| tf("{what} must be a number", &[("what", &what)]))
    }

    fn build_draft(&self, group_id: Option<GroupId>, cx: &App) -> Result<ProfileDraft, String> {
        let options = match self.protocol {
            Protocol::Ssh => ConnectionOptions::Ssh(SshOptions {
                auth: match self.auth {
                    AuthChoice::Password => SshAuthMethod::Password,
                    AuthChoice::Key => SshAuthMethod::PublicKey {
                        key_path: PathBuf::from(self.text(&self.key_path, cx)),
                    },
                    AuthChoice::Agent => SshAuthMethod::Agent,
                },
                connect_timeout_secs: self.number(&self.timeout, t("The timeout"), cx)?,
                keepalive_interval_secs: self.number(&self.keepalive, t("The keepalive interval"), cx)?,
                term: self.text(&self.term, cx),
                scrollback_lines: self.number(&self.scrollback, t("The scrollback"), cx)?,
            }),
            Protocol::Rdp => {
                let mut rdp = RdpOptions {
                    width: self.number(&self.width, t("The width"), cx)?,
                    height: self.number(&self.height, t("The height"), cx)?,
                    domain: Some(self.text(&self.domain, cx)).filter(|d| !d.is_empty()),
                    security: self.security,
                    connect_timeout_secs: self.number(&self.timeout, t("The timeout"), cx)?,
                    gateway: if self.gateway_enabled {
                        Some(RdpGateway {
                            host: self.text(&self.gateway_host, cx),
                            port: self.number(&self.gateway_port, t("The gateway port"), cx)?,
                            use_session_credentials: self.gateway_same_credentials,
                            username: if self.gateway_same_credentials {
                                String::new()
                            } else {
                                self.text(&self.gateway_username, cx)
                            },
                        })
                    } else {
                        None
                    },
                    ..RdpOptions::default()
                };
                self.rdp_channels.apply(&mut rdp);
                ConnectionOptions::Rdp(rdp)
            }
            Protocol::Ftp => ConnectionOptions::Ftp(FtpOptions {
                security: self.ftp_security,
                connect_timeout_secs: self.number(&self.timeout, t("The timeout"), cx)?,
                start_dir: Some(self.text(&self.start_dir, cx)).filter(|d| !d.is_empty()),
            }),
            Protocol::Local => ConnectionOptions::Local(LocalTerminalOptions {
                shell: if self.local_custom {
                    LocalShell::Program {
                        program: self.text(&self.program, cx),
                        args: split_args(&self.text(&self.args, cx)),
                    }
                } else {
                    self.local_shell.clone()
                },
                working_dir: Some(self.text(&self.working_dir, cx)).filter(|d| !d.is_empty()),
                scrollback_lines: self.number(&self.scrollback, t("The scrollback"), cx)?,
            }),
        };
        // A local terminal has no host, port or user name (ADR 0025).
        let local = self.protocol == Protocol::Local;
        let draft = ProfileDraft {
            name: self.text(&self.name, cx),
            host: if local {
                String::new()
            } else {
                self.text(&self.host, cx)
            },
            port: if local {
                0
            } else {
                self.number(&self.port, t("The port"), cx)?
            },
            username: if local {
                String::new()
            } else {
                self.text(&self.username, cx)
            },
            group_id,
            tags: self
                .text(&self.tags, cx)
                .split(',')
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
                .collect(),
            options,
        };
        draft.validate().map_err(|e| e.to_string())?;
        Ok(draft)
    }

    pub(crate) fn save(&mut self, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let details = ProfileDetails {
            favorite: self.favorite,
            color: self.color,
            notes: self.text(&self.notes, cx),
        };
        if let Err(error) = details.validate() {
            self.error = Some(error.to_string());
            cx.notify();
            return;
        }
        let group_name = self.text(&self.group, cx);
        let existing_group = self
            .state
            .read(cx)
            .catalog
            .groups
            .iter()
            .find(|g| g.name.eq_ignore_ascii_case(&group_name))
            .cloned();
        let new_group = (!group_name.is_empty() && existing_group.is_none()).then(|| ConnectionGroup {
            id: GroupId::new(),
            name: group_name.clone(),
        });
        if let Some(group) = &new_group
            && let Err(err) = group.validate()
        {
            self.error = Some(tf("Group: {err}", &[("err", &err)]));
            cx.notify();
            return;
        }
        let group_id = existing_group.map(|g| g.id).or(new_group.as_ref().map(|g| g.id));
        let draft = match self.build_draft(group_id, cx) {
            Ok(draft) => draft,
            Err(err) => {
                self.error = Some(err);
                cx.notify();
                return;
            }
        };
        // The gateway is never prompted for: a gateway that gets its own
        // credentials here needs its password now.
        let typed_gateway = self.gateway_secret.read(cx).text().to_owned();
        let had_own_gateway = self.editing.as_ref().is_some_and(
            |p| matches!(&p.options, ConnectionOptions::Rdp(rdp) if rdp.gateway_has_own_credentials()),
        );
        if typed_gateway.is_empty()
            && !had_own_gateway
            && matches!(&draft.options, ConnectionOptions::Rdp(rdp) if rdp.gateway_has_own_credentials())
        {
            self.error = Some(t("Enter the gateway password: the gateway does not ask for it.").into());
            cx.notify();
            return;
        }
        let typed_secret = self.secret.read(cx).text().to_owned();
        let has_saved = self.editing.as_ref().is_some_and(|p| p.has_saved_secret);
        let secret = if self.protocol == Protocol::Local {
            // Nothing to keep in the keychain for a local terminal.
            SecretUpdate::Keep
        } else if self.uses_agent() {
            // The agent signs: a secret typed before switching to it is
            // dropped, and one left from a former login is forgotten.
            if has_saved {
                SecretUpdate::Clear
            } else {
                SecretUpdate::Keep
            }
        } else if !typed_secret.is_empty() {
            SecretUpdate::Set(SecretString::new(typed_secret))
        } else if self.forget_secret {
            SecretUpdate::Clear
        } else {
            SecretUpdate::Keep
        };
        self.secret.update(cx, |input, cx| input.clear(cx));
        // Saved only while the gateway has its own credentials; the
        // services delete it otherwise.
        let gateway_secret = if typed_gateway.is_empty() {
            SecretUpdate::Keep
        } else {
            SecretUpdate::Set(SecretString::new(typed_gateway))
        };
        self.gateway_secret.update(cx, |input, cx| input.clear(cx));
        let id: Option<ProfileId> = self.editing.as_ref().map(|p| p.id);
        self.saving = true;
        self.error = None;
        let editor = cx.entity().downgrade();
        self.state.update(cx, |state, cx| {
            let services = state.services.clone();
            state.run_async(
                cx,
                async move {
                    if let Some(group) = new_group {
                        services.save_group(group).await?;
                    }
                    services
                        .save_profile_with_details(id, draft, secret, gateway_secret, Some(details))
                        .await
                },
                move |state, result, cx| {
                    match result {
                        Ok(profile) => {
                            state.notify_user(
                                NoticeLevel::Info,
                                tf("Profile “{name}” saved.", &[("name", &profile.name)]),
                                cx,
                            );
                            let _ = editor.update(cx, |_, cx| cx.emit(EditorEvent::Close));
                        }
                        Err(err) => {
                            let _ = editor.update(cx, |editor, cx| {
                                editor.saving = false;
                                editor.error = Some(err.to_string());
                                cx.notify();
                            });
                        }
                    }
                    state.reload_catalog(cx);
                },
            );
        });
        cx.notify();
    }

    fn delete(&mut self, cx: &mut Context<Self>) {
        let Some(profile) = self.editing.clone() else {
            return;
        };
        let editor = cx.entity().downgrade();
        self.state.update(cx, |state, cx| {
            let services = state.services.clone();
            state.run_async(
                cx,
                async move { services.delete_profile(profile.id).await },
                move |state, result, cx| {
                    match result {
                        Ok(()) => {
                            state.notify_user(
                                NoticeLevel::Info,
                                tf("Profile “{name}” deleted.", &[("name", &profile.name)]),
                                cx,
                            );
                            let _ = editor.update(cx, |_, cx| cx.emit(EditorEvent::Close));
                        }
                        Err(err) => state.notify_user(
                            NoticeLevel::Error,
                            tf("Delete failed: {err}", &[("err", &err)]),
                            cx,
                        ),
                    }
                    state.reload_catalog(cx);
                },
            );
        });
    }

    pub(crate) fn set_protocol(&mut self, protocol: Protocol, cx: &mut Context<Self>) {
        if self.protocol == protocol || self.editing.is_some() {
            return;
        }
        self.protocol = protocol;
        let port = protocol.default_port().to_string();
        self.port.update(cx, |i, cx| i.set_text(port, cx));
        let timeout = match protocol {
            Protocol::Ssh | Protocol::Local => SshOptions::default().connect_timeout_secs,
            Protocol::Rdp => RdpOptions::default().connect_timeout_secs,
            Protocol::Ftp => FtpOptions::default().connect_timeout_secs,
        };
        self.timeout
            .update(cx, |i, cx| i.set_text(timeout.to_string(), cx));
        if protocol == Protocol::Local {
            self.load_shells(cx);
        }
        cx.notify();
    }
}

impl ProfileEditor {
    /// Local annotations are independent of the selected protocol.
    fn render_details(&self, cx: &mut Context<Self>) -> gpui::Div {
        let mut colors = div().flex().items_center().gap_1().child(
            div()
                .mr_1()
                .text_xs()
                .text_color(theme::muted())
                .child(t("Color")),
        );
        for color in std::iter::once(None).chain(ProfileColor::ALL.map(Some)) {
            let label = color.map_or("none", ProfileColor::as_str);
            let selected = self.color == color;
            colors = colors.child(
                div()
                    .id(SharedString::from(format!("profile-color-{label}")))
                    .debug_selector(move || format!("profile-color-{label}"))
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(26.0))
                    .h(px(26.0))
                    .rounded_full()
                    .border_1()
                    .border_color(if selected { theme::text() } else { theme::border() })
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::surface_hover()))
                    .tooltip(tooltip(color.map_or(t("Clear color"), color_name)))
                    .child(match color {
                        Some(value) => div()
                            .rounded_full()
                            .w(px(16.0))
                            .h(px(16.0))
                            .bg(theme::profile_color(value)),
                        None => div().text_sm().text_color(theme::muted()).child("×"),
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.color = color;
                        cx.notify();
                    })),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                row()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .child(
                        checkbox("profile-favorite", t("Favorite"), self.favorite)
                            .debug_selector(|| "profile-favorite".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.favorite = !this.favorite;
                                cx.notify();
                            })),
                    )
                    .child(colors),
            )
            .child(field(
                tf(
                    "Local notes (plain text, up to {max} characters, never exported)",
                    &[("max", &domain::MAX_PROFILE_NOTES_CHARS)],
                ),
                self.notes.clone(),
            ))
    }

    /// Moves the focus to the next (or previous) field of the form, in the
    /// order they are drawn, wrapping around. Fields of the window behind
    /// the form (the sidebar search) are skipped.
    fn cycle_field(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Bounded: GPUI's tab order wraps, so the form is reached again.
        for _ in 0..64 {
            if forward {
                window.focus_next();
            } else {
                window.focus_prev();
            }
            if self.focus_handle.contains_focused(window, cx) {
                break;
            }
        }
        cx.stop_propagation();
    }

    /// Shell choice, custom command and terminal fields of a local
    /// terminal.
    fn render_local(&self, form: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        let mut choices: Vec<(String, LocalShell)> =
            vec![(t("Default shell").to_owned(), LocalShell::Default)];
        for shell in self.shells.iter().flatten() {
            choices.push((shell.label.clone(), shell.shell.clone()));
        }
        // A stored choice this computer does not offer (WSL elsewhere).
        if !choices.iter().any(|(_, shell)| *shell == self.local_shell) {
            choices.push((self.local_shell.label(), self.local_shell.clone()));
        }
        let mut chips = row().flex_wrap().gap_2();
        for (index, (label, shell)) in choices.into_iter().enumerate() {
            let selected = !self.local_custom && shell == self.local_shell;
            chips = chips.child(
                chip(SharedString::from(format!("shell-{index}")), label, selected)
                    .debug_selector(move || format!("shell-{index}"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.local_custom = false;
                        this.local_shell = shell.clone();
                        cx.notify();
                    })),
            );
        }
        chips = chips.child(
            chip("shell-custom", t("Custom command"), self.local_custom)
                .debug_selector(|| "shell-custom".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.local_custom = true;
                    cx.notify();
                })),
        );
        let mut form = form.child(section(t("Shell"))).child(chips);
        if self.shells.is_none() {
            form = form.child(
                div()
                    .text_xs()
                    .text_color(theme::muted())
                    .child(t("Looking for the shells of this computer…")),
            );
        }
        if self.local_custom {
            form = form
                .child(
                    row()
                        .child(div().flex_1().child(field(t("Program"), self.program.clone())))
                        .child(div().flex_1().child(field(t("Arguments"), self.args.clone()))),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme::muted())
                        .child(t(CUSTOM_COMMAND_NOTE)),
                );
        }
        form.child(div().text_xs().text_color(theme::muted()).child(t(LOCAL_NOTE)))
            .child(section(t("Terminal")))
            .child(
                row()
                    .child(
                        div()
                            .flex_1()
                            .child(field(t("Start folder"), self.working_dir.clone())),
                    )
                    .child(
                        div()
                            .w(px(160.0))
                            .child(field(t("Scrollback lines"), self.scrollback.clone())),
                    ),
            )
    }

    /// Whether the profile authenticates with the SSH agent (no secret).
    fn uses_agent(&self) -> bool {
        self.protocol == Protocol::Ssh && self.auth == AuthChoice::Agent
    }
}

fn section(title: &str) -> gpui::Div {
    div()
        .mt_3()
        .pb_1()
        .border_b_1()
        .border_color(theme::border())
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::muted())
        .child(title.to_uppercase())
}

fn row() -> gpui::Div {
    div().flex().flex_row().items_end().gap_3()
}

/// A checkbox with a one-line description under it.
fn option_row(checkbox: impl IntoElement, note: &'static str) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(checkbox)
        .child(div().pl_6().text_xs().text_color(theme::muted()).child(note))
}

impl Render for ProfileEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.focus_name {
            self.focus_name = false;
            window.focus(&self.name.focus_handle(cx));
        }
        let title = match &self.editing {
            Some(p) => tf("Edit connection — {name}", &[("name", &p.name)]),
            None => t("New connection").to_owned(),
        };
        let has_saved = self.editing.as_ref().is_some_and(|p| p.has_saved_secret);
        let secret_label = match (self.protocol, self.auth) {
            (Protocol::Ssh, AuthChoice::Key) => t("Key passphrase (saved in the system keychain)"),
            _ => t("Password (saved in the system keychain)"),
        };

        let mut form = div()
            .debug_selector(|| "profile-editor-form".into())
            .flex()
            .flex_col()
            .gap_3()
            // A fixed width (the window is at least 720 px wide): with
            // `w_full().max_w(..)` GPUI measures wrapped text at the full
            // window width, so the form came out shorter than its content
            // and the buttons spilled over its border.
            .w(px(640.0))
            .max_w_full()
            .p_6()
            .rounded_lg()
            .bg(theme::panel())
            .border_1()
            .border_color(theme::border())
            .shadow_lg()
            .text_color(theme::text())
            .child(
                div()
                    .relative()
                    .pb_1()
                    .text_lg()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_center()
                    .child(title)
                    .child(
                        div()
                            .id("editor-close")
                            .absolute()
                            .top_0()
                            .right_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(28.0))
                            .h(px(28.0))
                            .rounded_md()
                            .text_color(theme::muted())
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::surface_hover()).text_color(theme::text()))
                            .child("×")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(EditorEvent::Close))),
                    ),
            );

        if self.editing.is_none() {
            form = form.child(
                row()
                    .justify_center()
                    .child(
                        chip("proto-ssh", "SSH", self.protocol == Protocol::Ssh)
                            .on_click(cx.listener(|this, _, _, cx| this.set_protocol(Protocol::Ssh, cx))),
                    )
                    .child(
                        chip("proto-rdp", "RDP", self.protocol == Protocol::Rdp)
                            .on_click(cx.listener(|this, _, _, cx| this.set_protocol(Protocol::Rdp, cx))),
                    )
                    .child(
                        chip("proto-ftp", "FTP", self.protocol == Protocol::Ftp)
                            .debug_selector(|| "proto-ftp".into())
                            .on_click(cx.listener(|this, _, _, cx| this.set_protocol(Protocol::Ftp, cx))),
                    )
                    .child(
                        chip(
                            "proto-local",
                            t("Local terminal"),
                            self.protocol == Protocol::Local,
                        )
                        .debug_selector(|| "proto-local".into())
                        .on_click(cx.listener(|this, _, _, cx| this.set_protocol(Protocol::Local, cx))),
                    ),
            );
        }

        form = form.child(field(t("Name"), self.name.clone()));
        if self.protocol != Protocol::Local {
            form = form
                .child(
                    row()
                        .child(div().flex_1().child(field(t("Host"), self.host.clone())))
                        .child(div().w(px(110.0)).child(field(t("Port"), self.port.clone()))),
                )
                .child(field(t("User name"), self.username.clone()));
        }
        form = form
            .child(
                row()
                    .child(div().flex_1().child(field(t("Group"), self.group.clone())))
                    .child(div().flex_1().child(field(t("Tags"), self.tags.clone()))),
            )
            .child(self.render_details(cx));

        match self.protocol {
            Protocol::Ssh => {
                form = form.child(section(t("Authentication"))).child(
                    row()
                        .child(
                            chip("auth-pw", t("Password"), self.auth == AuthChoice::Password).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.auth = AuthChoice::Password;
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            chip("auth-key", t("Private key"), self.auth == AuthChoice::Key).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.auth = AuthChoice::Key;
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(
                            chip("auth-agent", t("SSH agent"), self.auth == AuthChoice::Agent)
                                .debug_selector(|| "auth-agent".into())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.auth = AuthChoice::Agent;
                                    cx.notify();
                                })),
                        ),
                );
                if self.auth == AuthChoice::Key {
                    form = form.child(field(
                        t("Private key file (OpenSSH format, mode 600)"),
                        self.key_path.clone(),
                    ));
                }
                form = form
                    .child(section(t("Terminal and network")))
                    .child(
                        row()
                            .child(div().flex_1().child(field("TERM", self.term.clone())))
                            .child(
                                div()
                                    .flex_1()
                                    .child(field(t("Scrollback lines"), self.scrollback.clone())),
                            ),
                    )
                    .child(
                        row()
                            .child(
                                div()
                                    .flex_1()
                                    .child(field(t("Connect timeout (s)"), self.timeout.clone())),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .child(field(t("Keepalive (s)"), self.keepalive.clone())),
                            ),
                    );
            }
            Protocol::Rdp => {
                form = form
                    .child(field(t("Domain"), self.domain.clone()))
                    .child(section(t("Display")))
                    .child(
                        row()
                            .child(
                                div()
                                    .flex_1()
                                    .child(field(t("Initial width"), self.width.clone())),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .child(field(t("Initial height"), self.height.clone())),
                            ),
                    )
                    .child(div().text_xs().text_color(theme::muted()).child(t(
                        "The resolution then follows the window size when the server supports it.",
                    )))
                    .child(section(t("Security (certificates are always verified)")))
                    .child(
                        row()
                            .child(
                                chip(
                                    "sec-neg",
                                    t("Negotiate"),
                                    self.security == RdpSecurityMode::Negotiate,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.security = RdpSecurityMode::Negotiate;
                                    cx.notify();
                                })),
                            )
                            .child(
                                chip("sec-nla", t("NLA only"), self.security == RdpSecurityMode::Nla)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.security = RdpSecurityMode::Nla;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                chip("sec-tls", t("TLS only"), self.security == RdpSecurityMode::Tls)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.security = RdpSecurityMode::Tls;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(field(t("Connect timeout (s)"), self.timeout.clone()));
                form = form.child(section(t("Gateway"))).child(option_row(
                    checkbox("rdp-gateway", t(RDP_GATEWAY_LABEL), self.gateway_enabled)
                        .debug_selector(|| "rdp-gateway".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.gateway_enabled = !this.gateway_enabled;
                            cx.notify();
                        })),
                    t(RDP_GATEWAY_NOTE),
                ));
                if self.gateway_enabled {
                    form = form
                        .child(
                            row()
                                .child(
                                    div()
                                        .flex_1()
                                        .child(field(t("Gateway host"), self.gateway_host.clone())),
                                )
                                .child(
                                    div()
                                        .w(px(110.0))
                                        .child(field(t("Gateway port"), self.gateway_port.clone())),
                                ),
                        )
                        .child(option_row(
                            checkbox(
                                "rdp-gateway-same",
                                t(RDP_GATEWAY_SAME_LABEL),
                                self.gateway_same_credentials,
                            )
                            .debug_selector(|| "rdp-gateway-same".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.gateway_same_credentials = !this.gateway_same_credentials;
                                cx.notify();
                            })),
                            t(RDP_GATEWAY_SAME_NOTE),
                        ));
                    if !self.gateway_same_credentials {
                        form = form.child(
                            row()
                                .child(
                                    div()
                                        .flex_1()
                                        .child(field(t("Gateway user name"), self.gateway_username.clone())),
                                )
                                .child(div().flex_1().child(field(
                                    t("Gateway password (saved in the system keychain)"),
                                    self.gateway_secret.clone(),
                                ))),
                        );
                    }
                }
                form = form
                    .child(section(t("Optional features")))
                    .child(option_row(
                        checkbox(
                            "rdp-gfx",
                            t(RDP_GRAPHICS_LABEL),
                            self.rdp_channels.graphics_pipeline,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.rdp_channels.graphics_pipeline = !this.rdp_channels.graphics_pipeline;
                            cx.notify();
                        })),
                        t(RDP_GRAPHICS_NOTE),
                    ))
                    .child(option_row(
                        checkbox("rdp-audio", t(RDP_AUDIO_LABEL), self.rdp_channels.audio).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.rdp_channels.audio = !this.rdp_channels.audio;
                                cx.notify();
                            }),
                        ),
                        t(RDP_AUDIO_NOTE),
                    ))
                    .child(option_row(
                        checkbox(
                            "rdp-clipboard",
                            t(RDP_CLIPBOARD_LABEL),
                            self.rdp_channels.clipboard,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.rdp_channels.clipboard = !this.rdp_channels.clipboard;
                            cx.notify();
                        })),
                        t(RDP_CLIPBOARD_NOTE),
                    ))
                    .child(option_row(
                        checkbox(
                            "rdp-clipboard-files",
                            t(RDP_FILES_LABEL),
                            self.rdp_channels.clipboard && self.rdp_channels.clipboard_files,
                        )
                        .when(!self.rdp_channels.clipboard, |s| s.opacity(0.5))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if this.rdp_channels.clipboard {
                                this.rdp_channels.clipboard_files = !this.rdp_channels.clipboard_files;
                            } else {
                                // Ticking files turns text sharing on too.
                                this.rdp_channels.clipboard = true;
                                this.rdp_channels.clipboard_files = true;
                            }
                            cx.notify();
                        })),
                        t(RDP_FILES_NOTE),
                    ))
                    .child(div().text_xs().text_center().text_color(theme::muted()).child(t(
                        "Drive, printer, smart-card and port redirection are not available.",
                    )));
            }
            Protocol::Local => form = self.render_local(form, cx),
            Protocol::Ftp => {
                let plain = self.ftp_security == FtpSecurity::Plain;
                form = form.child(section(t("Security"))).child(
                    row()
                        .child(
                            chip("ftp-tls", t("FTPS (explicit TLS)"), !plain)
                                .debug_selector(|| "ftp-tls".into())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.ftp_security = FtpSecurity::ExplicitTls;
                                    cx.notify();
                                })),
                        )
                        .child(
                            chip("ftp-plain", t("Plain FTP (unencrypted)"), plain)
                                .debug_selector(|| "ftp-plain".into())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.ftp_security = FtpSecurity::Plain;
                                    cx.notify();
                                })),
                        ),
                );
                form = if plain {
                    form.child(
                        div()
                            .debug_selector(|| "profile-editor-plain-ftp-warning".into())
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .bg(theme::danger_soft())
                            .border_1()
                            .border_color(theme::danger())
                            .text_sm()
                            .text_color(theme::text())
                            .child(t(PLAIN_FTP_WARNING)),
                    )
                } else {
                    form.child(div().text_xs().text_color(theme::muted()).child(t(FTPS_NOTE)))
                };
                form = form.child(section(t("Folder and network"))).child(
                    row()
                        .child(
                            div()
                                .flex_1()
                                .child(field(t("Start folder"), self.start_dir.clone())),
                        )
                        .child(
                            div()
                                .w(px(160.0))
                                .child(field(t("Connect timeout (s)"), self.timeout.clone())),
                        ),
                );
            }
        }

        if self.protocol == Protocol::Local {
            // No secret.
        } else if self.uses_agent() {
            form = form.child(
                div()
                    .debug_selector(|| "profile-editor-agent-note".into())
                    .text_xs()
                    .text_center()
                    .text_color(theme::muted())
                    .child(t(AGENT_NOTE)),
            );
        } else {
            form = form
                .child(section(t("Secret")))
                .child(field(secret_label, self.secret.clone()));
        }
        if has_saved && !self.uses_agent() && self.protocol != Protocol::Local {
            form = form.child(
                checkbox("forget-secret", t("Forget the saved secret"), self.forget_secret).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.forget_secret = !this.forget_secret;
                        cx.notify();
                    }),
                ),
            );
        }
        if let Some(error) = &self.error {
            form = form.child(
                div()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .bg(theme::danger_soft())
                    .border_1()
                    .border_color(theme::danger())
                    .text_sm()
                    .text_center()
                    .text_color(theme::text())
                    .child(error.clone()),
            );
        }

        let mut actions = row()
            .debug_selector(|| "profile-editor-actions".into())
            .items_center()
            .justify_center()
            .flex_wrap()
            .pt_3()
            .child(
                button(
                    "editor-save",
                    if self.saving { t("Saving…") } else { t("Save") },
                    true,
                )
                .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
            )
            .child(
                button("editor-cancel", t("Cancel"), false).on_click(cx.listener(|_, _, _, cx| {
                    cx.emit(EditorEvent::Close);
                })),
            );
        if self.editing.is_some() {
            actions = if self.confirm_delete {
                actions
                    .child(
                        danger_button("editor-delete-confirm", t("Confirm deletion"))
                            .on_click(cx.listener(|this, _, _, cx| this.delete(cx))),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme::muted())
                            .child(t("Open sessions are not affected.")),
                    )
            } else {
                actions.child(button("editor-delete", t("Delete…"), false).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.confirm_delete = true;
                        cx.notify();
                    },
                )))
            };
        }
        div()
            .id("profile-editor")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &crate::text_input::NextField, window, cx| {
                this.cycle_field(true, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &crate::text_input::PreviousField, window, cx| {
                    this.cycle_field(false, window, cx)
                }),
            )
            // Escape closes the form (Enter in a field saves it).
            .on_key_down(cx.listener(|_, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    cx.emit(EditorEvent::Close);
                }
            }))
            .flex()
            .flex_col()
            .items_center()
            .size_full()
            .px_6()
            .py_10()
            .overflow_y_scroll()
            .child(form.child(actions))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_choice_round_trips_and_new_profiles_tick_everything() {
        let defaults = RdpChannelChoice::from_options(&RdpOptions::default());
        assert_eq!(
            defaults,
            RdpChannelChoice {
                graphics_pipeline: true,
                audio: true,
                clipboard: true,
                clipboard_files: true,
            }
        );
        let choice = RdpChannelChoice {
            graphics_pipeline: true,
            audio: false,
            clipboard: true,
            clipboard_files: true,
        };
        let mut options = RdpOptions::default();
        choice.apply(&mut options);
        assert!(options.graphics_pipeline && !options.audio && options.clipboard && options.clipboard_files);
        assert_eq!(RdpChannelChoice::from_options(&options), choice);
        // Files never stay on without the clipboard.
        let files_only = RdpChannelChoice {
            clipboard_files: true,
            ..RdpChannelChoice::default()
        };
        let mut options = RdpOptions::default();
        files_only.apply(&mut options);
        assert!(!options.clipboard_files);
    }

    #[test]
    fn custom_command_arguments_split_on_whitespace() {
        assert_eq!(split_args(""), Vec::<String>::new());
        assert_eq!(
            split_args("  -NoLogo   -NoExit\t-x "),
            ["-NoLogo", "-NoExit", "-x"]
        );
    }

    #[test]
    fn option_descriptions_are_one_line() {
        for note in [
            RDP_GRAPHICS_NOTE,
            RDP_AUDIO_NOTE,
            RDP_CLIPBOARD_NOTE,
            RDP_FILES_NOTE,
            RDP_GATEWAY_NOTE,
            RDP_GATEWAY_SAME_NOTE,
            FTPS_NOTE,
            LOCAL_NOTE,
            CUSTOM_COMMAND_NOTE,
        ] {
            assert!(!note.contains('\n'));
            assert!(note.len() < 200, "{note}");
        }
    }
}
