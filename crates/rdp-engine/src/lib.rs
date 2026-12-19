//! RDP engine: runs one FreeRDP client per session on a dedicated thread.
//!
//! Threading model (see `docs/decisions/0003-rdp-engine-thread.md`):
//! * the FreeRDP client lives on its own OS thread, created per connection
//!   attempt; it never runs on the UI thread or a Tokio worker;
//! * the async side forwards input commands through a bounded channel and
//!   wakes the thread with a winpr event;
//! * cancellation aborts a blocking connect through FreeRDP's thread-safe
//!   abort function. An independent task joins the native thread even if
//!   the forwarding task times out during shutdown;
//! * frames are copied (dirty rectangle only) into the shared
//!   [`protocol_api::FrameBuffer`]; notifications are coalesced by the
//!   [`protocol_api::RenderSignal`];
//! * view size changes (`EngineCommand::RdpResize`) go through a
//!   latest-wins slot and are debounced ([`resize`]) before being sent on
//!   the Display Control channel (dynamic resolution, ADR 0011);
//! * optional channels (graphics pipeline, audio playback, text clipboard)
//!   are enabled per profile ([`RdpChannelOptions`], ADR 0012). Local
//!   clipboard text goes through a latest-wins slot; remote clipboard text
//!   is reported with [`protocol_api::EngineEvent::RemoteClipboard`]. Both
//!   are bounded by [`protocol_api::MAX_CLIPBOARD_TEXT_BYTES`] and never
//!   logged.
//!
//! A crash inside FreeRDP (memory corruption) would still take the process
//! down: process isolation is a documented follow-up, not implemented.

pub mod keymap;
pub mod resize;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use domain::{RdpSecurityMode, SecretString};
use protocol_api::{BoxFuture, EngineContext, RenderSignal, SessionEngine, SharedFrame, TrustVerifier};
use tokio::runtime::Handle;

/// Everything needed to open one RDP connection.
pub struct RdpConnectRequest {
    /// Host.
    pub host: String,
    /// Port.
    pub port: u16,
    /// User name.
    pub username: String,
    /// Password.
    pub password: SecretString,
    /// Windows domain (may be empty).
    pub domain: String,
    /// Desktop width.
    pub width: u32,
    /// Desktop height.
    pub height: u32,
    /// Security mode.
    pub security: RdpSecurityMode,
    /// Connection timeout.
    pub connect_timeout: Duration,
    /// Private FreeRDP configuration directory.
    pub config_dir: PathBuf,
    /// Optional channels.
    pub channels: RdpChannelOptions,
    /// RD Gateway to connect through (ADR 0024); direct when `None`.
    pub gateway: Option<RdpGatewayRequest>,
}

/// RD Gateway of a connection (ADR 0024). Its certificate is verified like
/// the server's, under the gateway's host and port.
pub struct RdpGatewayRequest {
    /// Gateway host.
    pub host: String,
    /// Gateway port.
    pub port: u16,
    /// The gateway's own user name and password; the session's are used
    /// when `None`.
    pub own_credentials: Option<(String, SecretString)>,
}

/// Optional RDP channels, each enabled explicitly per profile (ADR 0012).
/// Device redirection (drives, printers, smart cards, ports) is never
/// enabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RdpChannelOptions {
    /// Graphics pipeline (MS-RDPEGFX).
    pub graphics_pipeline: bool,
    /// Remote audio played locally.
    pub audio: bool,
    /// Plain-text clipboard in both directions.
    pub clipboard: bool,
    /// Files through the clipboard in both directions (ADR 0013); only
    /// effective with `clipboard`.
    pub clipboard_files: bool,
}

impl From<&domain::RdpOptions> for RdpChannelOptions {
    fn from(options: &domain::RdpOptions) -> Self {
        Self {
            graphics_pipeline: options.graphics_pipeline,
            audio: options.audio,
            clipboard: options.clipboard,
            clipboard_files: options.clipboard && options.clipboard_files,
        }
    }
}

impl std::fmt::Debug for RdpConnectRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print host, user or password.
        f.debug_struct("RdpConnectRequest")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("security", &self.security)
            .field("channels", &self.channels)
            .field("gateway", &self.gateway.is_some())
            .finish_non_exhaustive()
    }
}

/// Whether this build can open RDP sessions.
pub const fn is_supported() -> bool {
    cfg!(feature = "freerdp")
}

/// Version of the linked FreeRDP library, if any.
pub fn backend_version() -> Option<String> {
    #[cfg(feature = "freerdp")]
    {
        Some(rdp_ffi::freerdp_version())
    }
    #[cfg(not(feature = "freerdp"))]
    {
        None
    }
}

/// Wheel flags for `PTR_FLAGS_WHEEL`/`PTR_FLAGS_HWHEEL` with a 9-bit two's
/// complement rotation value (MS-RDPBCGR 2.2.8.1.1.3.1.1.3).
pub fn wheel_flags(delta: i16, horizontal: bool) -> u16 {
    const WHEEL: u16 = 0x0200;
    const HWHEEL: u16 = 0x0400;
    const NEGATIVE: u16 = 0x0100;
    const MASK: u16 = 0x01FF;
    let delta = delta.clamp(-255, 255);
    let mut flags = if horizontal { HWHEEL } else { WHEEL };
    // Two's complement in 9 bits; the sign bit is PTR_FLAGS_WHEEL_NEGATIVE.
    flags |= (delta as u16) & MASK;
    if delta < 0 {
        flags |= NEGATIVE;
    }
    flags
}

/// The RDP engine for one connection attempt.
pub struct RdpEngine {
    request: RdpConnectRequest,
    frame: SharedFrame,
    signal: Arc<RenderSignal>,
    verifier: Arc<dyn TrustVerifier>,
    runtime: Handle,
}

impl RdpEngine {
    /// Creates an engine. `runtime` is used by the RDP thread to wait for
    /// trust decisions.
    pub fn new(
        request: RdpConnectRequest,
        frame: SharedFrame,
        signal: Arc<RenderSignal>,
        verifier: Arc<dyn TrustVerifier>,
        runtime: Handle,
    ) -> Self {
        Self {
            request,
            frame,
            signal,
            verifier,
            runtime,
        }
    }
}

impl SessionEngine for RdpEngine {
    fn run(self: Box<Self>, ctx: EngineContext) -> BoxFuture<'static, ()> {
        #[cfg(feature = "freerdp")]
        {
            Box::pin(native::run(*self, ctx, None))
        }
        #[cfg(not(feature = "freerdp"))]
        {
            let _ = (
                &self.request,
                &self.frame,
                &self.signal,
                &self.verifier,
                &self.runtime,
            );
            Box::pin(async move {
                ctx.status(domain::SessionStatus::Failed(domain::SessionFailure::new(
                    domain::FailureKind::Unsupported,
                    "this build does not include the RDP engine",
                )))
                .await;
            })
        }
    }

    #[cfg(feature = "freerdp")]
    fn run_tracked(
        self: Box<Self>,
        ctx: EngineContext,
        worker: tokio_util::task::task_tracker::TaskTrackerToken,
    ) -> BoxFuture<'static, ()> {
        Box::pin(native::run(*self, ctx, Some(worker)))
    }
}

#[cfg(feature = "freerdp")]
mod native;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_encoding() {
        assert_eq!(wheel_flags(120, false), 0x0200 | 0x0078);
        assert_eq!(wheel_flags(-120, false), 0x0200 | 0x0188);
        assert_eq!(wheel_flags(-120, false) & 0x0100, 0x0100);
        assert_eq!(wheel_flags(120, true), 0x0400 | 0x0078);
        assert_eq!(wheel_flags(i16::MAX, false), 0x0200 | 0x00FF);
        assert_eq!(wheel_flags(i16::MIN, false), 0x0200 | 0x0101);
    }

    #[test]
    fn channel_options_follow_the_profile() {
        // New profiles open every optional channel; the engine's own
        // default opens none.
        assert_eq!(
            RdpChannelOptions::from(&domain::RdpOptions::default()),
            RdpChannelOptions {
                graphics_pipeline: true,
                audio: true,
                clipboard: true,
                clipboard_files: true,
            }
        );
        assert_eq!(
            RdpChannelOptions::default(),
            RdpChannelOptions {
                graphics_pipeline: false,
                audio: false,
                clipboard: false,
                clipboard_files: false,
            }
        );
        let options = domain::RdpOptions {
            graphics_pipeline: true,
            audio: false,
            clipboard: true,
            clipboard_files: true,
            ..domain::RdpOptions::default()
        };
        assert_eq!(
            RdpChannelOptions::from(&options),
            RdpChannelOptions {
                graphics_pipeline: true,
                audio: false,
                clipboard: true,
                clipboard_files: true,
            }
        );
        // Files never travel without the clipboard.
        let files_only = domain::RdpOptions {
            clipboard: false,
            clipboard_files: true,
            ..domain::RdpOptions::default()
        };
        assert!(!RdpChannelOptions::from(&files_only).clipboard_files);
    }

    #[test]
    fn request_debug_hides_connection_details() {
        let request = RdpConnectRequest {
            host: "secret-host".into(),
            port: 3389,
            username: "secret-user".into(),
            password: SecretString::from("secret-pw"),
            domain: String::new(),
            width: 800,
            height: 600,
            security: RdpSecurityMode::Negotiate,
            connect_timeout: Duration::from_secs(5),
            config_dir: PathBuf::from("/tmp"),
            channels: RdpChannelOptions::default(),
            gateway: Some(RdpGatewayRequest {
                host: "secret-gateway".into(),
                port: 443,
                own_credentials: Some(("secret-gw-user".into(), SecretString::from("secret-gw-pw"))),
            }),
        };
        let text = format!("{request:?}");
        assert!(!text.contains("secret"));
    }
}
