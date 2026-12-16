//! Unit tests of the client wrapper: settings, channel policy, lifecycle
//! and connection errors.

use std::ptr;

use super::*;
use crate::callbacks::{KnownChannel, known_channel};

struct NoopCallbacks;

impl ClientCallbacks for NoopCallbacks {
    fn verify_certificate(&mut self, _info: CertificateInfo) -> bool {
        false
    }
    fn on_resize(&mut self, _width: u32, _height: u32) {}
    fn on_frame(&mut self, _update: FrameUpdate<'_>) {}
    fn on_cursor(&mut self, _cursor: CursorUpdate<'_>) {}
}

pub(crate) fn config(dir: &str) -> ClientConfig<'_> {
    ClientConfig {
        host: "127.0.0.1",
        port: 1,
        username: "user",
        password: "pw",
        domain: "",
        width: 800,
        height: 600,
        security: SecurityMode::Negotiate,
        tcp_timeout_ms: 2000,
        config_dir: dir,
        options: ChannelOptions::default(),
        gateway: None,
    }
}

const EVERY_OPTION: ChannelOptions = ChannelOptions {
    graphics_pipeline: true,
    audio: true,
    clipboard: true,
    clipboard_files: true,
};

const TEXT_ONLY: ChannelOptions = ChannelOptions {
    graphics_pipeline: false,
    audio: false,
    clipboard: true,
    clipboard_files: false,
};

impl RdpClient {
    fn bool_setting(&self, key: sys::FreeRDP_Settings_Keys_Bool) -> bool {
        // SAFETY: the context and its settings are alive.
        unsafe { sys::freerdp_settings_get_bool((*self.rdp_context()).settings, key) != FALSE }
    }

    fn u32_setting(&self, key: sys::FreeRDP_Settings_Keys_UInt32) -> u32 {
        // SAFETY: the context and its settings are alive.
        unsafe { sys::freerdp_settings_get_uint32((*self.rdp_context()).settings, key) }
    }

    fn string_setting(&self, key: sys::FreeRDP_Settings_Keys_String) -> String {
        // SAFETY: the context and its settings are alive; the getter
        // returns null or a NUL-terminated string owned by the settings.
        unsafe {
            cstr_to_string(sys::freerdp_settings_get_string(
                (*self.rdp_context()).settings,
                key,
            ))
        }
    }
}

fn loaded(options: ChannelOptions) -> LoadedChannelSettings {
    LoadedChannelSettings {
        forbidden_redirection: false,
        device_count: 0,
        clipboard: options.clipboard,
        clipboard_feature_mask: clipboard_feature_mask(options),
        audio_playback: options.audio,
        graphics_pipeline: options.graphics_pipeline,
    }
}

#[test]
fn settings_follow_channel_options() {
    use sys::*;
    let dir = std::env::temp_dir();
    let dir = dir.to_string_lossy();
    let cases = [
        ChannelOptions::default(),
        ChannelOptions {
            graphics_pipeline: true,
            ..ChannelOptions::default()
        },
        ChannelOptions {
            audio: true,
            ..ChannelOptions::default()
        },
        TEXT_ONLY,
        // Files without the clipboard: no effect.
        ChannelOptions {
            clipboard_files: true,
            ..ChannelOptions::default()
        },
        EVERY_OPTION,
    ];
    for options in cases {
        let mut cfg = config(&dir);
        cfg.options = options;
        let client = RdpClient::new(&cfg, Box::new(NoopCallbacks)).expect("client");
        assert_eq!(client.options(), options);
        assert_eq!(
            client.bool_setting(FreeRDP_Settings_Keys_Bool_FreeRDP_SupportGraphicsPipeline),
            options.graphics_pipeline
        );
        assert_eq!(
            client.bool_setting(FreeRDP_Settings_Keys_Bool_FreeRDP_AudioPlayback),
            options.audio
        );
        assert_eq!(
            client.bool_setting(FreeRDP_Settings_Keys_Bool_FreeRDP_RedirectClipboard),
            options.clipboard
        );
        let mask = client.u32_setting(FreeRDP_Settings_Keys_UInt32_FreeRDP_ClipboardFeatureMask);
        assert_eq!(
            mask & CLIPBOARD_FILES != 0,
            options.files_enabled(),
            "file transfer only when requested"
        );
        assert_eq!(
            mask & CLIPBOARD_FILES,
            if options.files_enabled() {
                CLIPBOARD_FILES
            } else {
                0
            }
        );
        assert_eq!(mask != 0, options.clipboard);
        // Devices are never redirected, whatever the options.
        for key in FORBIDDEN_REDIRECTIONS {
            assert!(!client.bool_setting(key), "forbidden redirection {key} is on");
        }
        assert!(!client.bool_setting(FreeRDP_Settings_Keys_Bool_FreeRDP_DeviceRedirection));
        assert_eq!(
            client.u32_setting(FreeRDP_Settings_Keys_UInt32_FreeRDP_DeviceCount),
            0
        );
        // No H.264 requirement.
        assert!(!client.bool_setting(FreeRDP_Settings_Keys_Bool_FreeRDP_GfxH264));
        assert!(!client.bool_setting(FreeRDP_Settings_Keys_Bool_FreeRDP_GfxAVC444));
        assert!(!client.bool_setting(FreeRDP_Settings_Keys_Bool_FreeRDP_GfxAVC444v2));
        assert!(!client.bool_setting(FreeRDP_Settings_Keys_Bool_FreeRDP_BitmapCachePersistEnabled));
        // Channel callbacks run on the client thread.
        assert!(client.bool_setting(FreeRDP_Settings_Keys_Bool_FreeRDP_SynchronousDynamicChannels));
        assert_ne!(
            client.u32_setting(FreeRDP_Settings_Keys_UInt32_FreeRDP_ThreadingFlags)
                & THREADING_FLAGS_DISABLE_THREADS,
            0
        );
        // Security settings are unaffected.
        assert!(!client.bool_setting(FreeRDP_Settings_Keys_Bool_FreeRDP_RdpSecurity));
        assert!(!client.bool_setting(FreeRDP_Settings_Keys_Bool_FreeRDP_IgnoreCertificate));
    }
}

#[test]
fn gateway_is_off_without_a_gateway() {
    let dir = std::env::temp_dir();
    let dir = dir.to_string_lossy();
    let client = RdpClient::new(&config(&dir), Box::new(NoopCallbacks)).expect("client");
    assert!(!client.bool_setting(sys::FreeRDP_Settings_Keys_Bool_FreeRDP_GatewayEnabled));
}

#[test]
fn gateway_settings_follow_the_config() {
    use sys::*;
    let dir = std::env::temp_dir();
    let dir = dir.to_string_lossy();
    for use_session_credentials in [true, false] {
        let mut cfg = config(&dir);
        cfg.domain = "CORP";
        cfg.gateway = Some(GatewayConfig {
            host: "gw.example.test",
            port: 8443,
            use_session_credentials,
            username: "gw-user",
            password: "gw-pw",
        });
        let client = RdpClient::new(&cfg, Box::new(NoopCallbacks)).expect("client");
        assert!(client.bool_setting(FreeRDP_Settings_Keys_Bool_FreeRDP_GatewayEnabled));
        assert!(!client.bool_setting(FreeRDP_Settings_Keys_Bool_FreeRDP_GatewayBypassLocal));
        assert_eq!(
            client.bool_setting(FreeRDP_Settings_Keys_Bool_FreeRDP_GatewayUseSameCredentials),
            use_session_credentials
        );
        assert_eq!(
            client.string_setting(FreeRDP_Settings_Keys_String_FreeRDP_GatewayHostname),
            "gw.example.test"
        );
        assert_eq!(
            client.u32_setting(FreeRDP_Settings_Keys_UInt32_FreeRDP_GatewayPort),
            8443
        );
        assert_eq!(
            client.u32_setting(FreeRDP_Settings_Keys_UInt32_FreeRDP_GatewayUsageMethod),
            TSC_PROXY_MODE_DIRECT
        );
        let (user, password, domain) = if use_session_credentials {
            ("user", "pw", "CORP")
        } else {
            ("gw-user", "gw-pw", "")
        };
        assert_eq!(
            client.string_setting(FreeRDP_Settings_Keys_String_FreeRDP_GatewayUsername),
            user
        );
        assert_eq!(
            client.string_setting(FreeRDP_Settings_Keys_String_FreeRDP_GatewayPassword),
            password
        );
        assert_eq!(
            client.string_setting(FreeRDP_Settings_Keys_String_FreeRDP_GatewayDomain),
            domain
        );
        // The server's settings and certificate checks are unchanged.
        assert_eq!(
            client.string_setting(FreeRDP_Settings_Keys_String_FreeRDP_ServerHostname),
            "127.0.0.1"
        );
        assert!(!client.bool_setting(FreeRDP_Settings_Keys_Bool_FreeRDP_IgnoreCertificate));
        assert!(!client.bool_setting(FreeRDP_Settings_Keys_Bool_FreeRDP_AutoAcceptCertificate));
    }
}

#[test]
fn gateway_nul_bytes_are_rejected() {
    let dir = std::env::temp_dir();
    let dir = dir.to_string_lossy();
    let mut cfg = config(&dir);
    cfg.gateway = Some(GatewayConfig {
        host: "gw.example.test",
        port: 443,
        use_session_credentials: false,
        username: "gw-user",
        password: "a\0b",
    });
    assert_eq!(
        RdpClient::new(&cfg, Box::new(NoopCallbacks)).err(),
        Some(ClientError::InvalidString)
    );
}

#[test]
fn gateway_authentication_reasons_are_recognized() {
    use crate::callbacks::is_gateway_auth;
    for reason in [
        sys::rdp_auth_reason_GW_AUTH_HTTP,
        sys::rdp_auth_reason_GW_AUTH_RDG,
        sys::rdp_auth_reason_GW_AUTH_RPC,
    ] {
        assert!(is_gateway_auth(reason));
    }
    for reason in [
        sys::rdp_auth_reason_AUTH_NLA,
        sys::rdp_auth_reason_AUTH_TLS,
        sys::rdp_auth_reason_AUTH_RDP,
    ] {
        assert!(!is_gateway_auth(reason));
    }
}

#[test]
fn channel_policy_accepts_the_requested_channels() {
    for options in [ChannelOptions::default(), TEXT_ONLY, EVERY_OPTION] {
        assert_eq!(check_channel_policy(loaded(options), options), Ok(()));
    }
}

#[test]
fn channel_policy_rejects_devices_and_unrequested_channels() {
    let none = ChannelOptions::default();
    let reject = |change: fn(&mut LoadedChannelSettings), options: ChannelOptions| {
        let mut settings = loaded(options);
        change(&mut settings);
        check_channel_policy(settings, options).is_err()
    };
    assert!(reject(|s| s.forbidden_redirection = true, EVERY_OPTION));
    assert!(reject(|s| s.device_count = 1, EVERY_OPTION));
    assert!(reject(|s| s.clipboard = true, none));
    assert!(reject(|s| s.clipboard_feature_mask |= CLIPBOARD_FILES, TEXT_ONLY));
    assert!(reject(
        |s| s.clipboard_feature_mask |= sys::CLIPRDR_FLAG_LOCAL_TO_REMOTE_FILES,
        TEXT_ONLY
    ));
    assert!(reject(
        |s| s.clipboard_feature_mask &= !CLIPBOARD_FILES,
        EVERY_OPTION
    ));
    assert!(reject(|s| s.audio_playback = true, none));
    assert!(reject(|s| s.graphics_pipeline = true, none));
    assert!(reject(|s| s.clipboard = false, EVERY_OPTION));
}

#[test]
fn client_with_every_option_is_created_and_freed() {
    let dir = std::env::temp_dir();
    let dir = dir.to_string_lossy();
    for _ in 0..3 {
        let mut cfg = config(&dir);
        cfg.options = EVERY_OPTION;
        let mut client = RdpClient::new(&cfg, Box::new(NoopCallbacks)).expect("client");
        // Before the channel is open, local text is kept for later.
        assert_eq!(client.offer_clipboard_text("text"), ClipboardOffer::Pending);
        assert_eq!(client.offer_clipboard_text(""), ClipboardOffer::Rejected);
        assert_eq!(client.take_clipboard_text(), None);
        // Files too; nothing is announced by the server yet.
        let file = std::env::temp_dir().join(format!("pearl-ffi-offer-{}", std::process::id()));
        std::fs::write(&file, b"x").expect("write");
        let files = collect_local_files(std::slice::from_ref(&file)).expect("collect");
        assert_eq!(client.offer_clipboard_files(files), ClipboardOffer::Pending);
        let _ = std::fs::remove_file(&file);
        assert_eq!(client.take_remote_files(), None);
        assert_eq!(
            client.save_remote_files(&std::env::temp_dir()),
            Err(DownloadError::Interrupted)
        );
        assert_eq!(client.take_download_event(), None);
        client.wake_handle().wake();
        drop(client);
    }
}

#[test]
fn clipboard_is_inert_when_disabled() {
    let dir = std::env::temp_dir();
    let dir = dir.to_string_lossy();
    let mut client = RdpClient::new(&config(&dir), Box::new(NoopCallbacks)).expect("client");
    assert_eq!(client.offer_clipboard_text("text"), ClipboardOffer::Disabled);
    assert_eq!(client.take_clipboard_text(), None);
}

#[test]
fn refused_connection_with_every_option_loads_channels_within_policy() {
    // FreeRDP loads the channels (cliprdr, rdpsnd, rdpdr, drdynvc with
    // rdpgfx and disp) before opening the socket, so this exercises the
    // real loader, the policy check and the teardown of every channel.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    drop(listener);
    let dir = std::env::temp_dir();
    let dir = dir.to_string_lossy();
    for options in [ChannelOptions::default(), TEXT_ONLY, EVERY_OPTION] {
        let mut cfg = config(&dir);
        cfg.port = port;
        cfg.options = options;
        let mut client = RdpClient::new(&cfg, Box::new(NoopCallbacks)).expect("client");
        let err = client.connect().expect_err("nothing listens");
        assert!(!err.channel_policy_violation, "{}", err.name);
        assert!(client.state().channels_checked);
        assert_eq!(
            client.u32_setting(sys::FreeRDP_Settings_Keys_UInt32_FreeRDP_DeviceCount),
            0
        );
        assert_eq!(
            client.bool_setting(sys::FreeRDP_Settings_Keys_Bool_FreeRDP_RedirectClipboard),
            options.clipboard
        );
    }
}

#[test]
fn physical_size_follows_density() {
    // 96 px at 96 DPI is one inch.
    assert_eq!(physical_size_mm(960, 100), 254);
    // A 150 % scale means 144 DPI: the same pixels are smaller.
    assert_eq!(physical_size_mm(1440, 150), 254);
    assert_eq!(physical_size_mm(0, 100), 10);
    assert_eq!(physical_size_mm(u32::MAX, 100), 10_000);
    assert_eq!(physical_size_mm(1000, 0), physical_size_mm(1000, 1));
}

#[test]
fn channel_names_match() {
    // SAFETY: NUL-terminated literals and null are accepted inputs.
    unsafe {
        assert_eq!(
            known_channel(c"Microsoft::Windows::RDS::DisplayControl".as_ptr()),
            Some(KnownChannel::Display)
        );
        assert_eq!(
            known_channel(c"Microsoft::Windows::RDS::Graphics".as_ptr()),
            Some(KnownChannel::Graphics)
        );
        assert_eq!(known_channel(c"cliprdr".as_ptr()), Some(KnownChannel::Clipboard));
        assert_eq!(known_channel(c"rdpsnd".as_ptr()), None);
        assert_eq!(known_channel(c"rdpdr".as_ptr()), None);
        assert_eq!(known_channel(ptr::null()), None);
    }
}

#[test]
fn layout_is_not_sent_before_connection() {
    let dir = std::env::temp_dir();
    let dir = dir.to_string_lossy();
    let mut client = RdpClient::new(&config(&dir), Box::new(NoopCallbacks)).expect("client");
    assert!(!client.display_control_ready());
    let layout = DisplayLayout {
        width: 1024,
        height: 768,
        scale_percent: 100,
    };
    assert_eq!(client.send_display_layout(layout), DisplayOutcome::NotReady);
}

#[test]
fn pixel_format_matches_header_definition() {
    assert_eq!(PIXEL_FORMAT_BGRA32, 0x2004_8888);
}

#[test]
fn version_is_freerdp3() {
    assert!(freerdp_version().starts_with('3'), "{}", freerdp_version());
}

#[test]
fn client_is_created_and_freed() {
    let dir = std::env::temp_dir();
    let dir = dir.to_string_lossy();
    for _ in 0..3 {
        let client = RdpClient::new(&config(&dir), Box::new(NoopCallbacks)).expect("client");
        client.wake_handle().wake();
        let abort = client.abort_handle();
        drop(client);
        // Aborting after drop is a harmless no-op.
        abort.abort();
    }
}

#[test]
fn nul_bytes_are_rejected() {
    let dir = std::env::temp_dir();
    let dir = dir.to_string_lossy();
    let mut cfg = config(&dir);
    cfg.password = "a\0b";
    assert_eq!(
        RdpClient::new(&cfg, Box::new(NoopCallbacks)).err(),
        Some(ClientError::InvalidString)
    );
}

#[test]
fn refused_connection_reports_an_error() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    drop(listener);
    let dir = std::env::temp_dir();
    let dir = dir.to_string_lossy();
    let mut cfg = config(&dir);
    cfg.port = port;
    let mut client = RdpClient::new(&cfg, Box::new(NoopCallbacks)).expect("client");
    let err = client.connect().expect_err("nothing listens");
    assert!(!err.certificate_rejected);
    assert!(!err.name.is_empty());
}

#[test]
fn abort_from_another_thread_is_safe() {
    // A listener that accepts but never answers keeps the connect
    // blocking until aborted.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let dir = std::env::temp_dir();
    let dir = dir.to_string_lossy().into_owned();
    let mut cfg = config(&dir);
    cfg.port = port;
    cfg.tcp_timeout_ms = 30_000;
    let mut client = RdpClient::new(&cfg, Box::new(NoopCallbacks)).expect("client");
    let abort = client.abort_handle();
    let aborter = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        abort.abort();
    });
    let started = std::time::Instant::now();
    assert!(client.connect().is_err());
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    aborter.join().expect("join");
    drop(listener);
}
