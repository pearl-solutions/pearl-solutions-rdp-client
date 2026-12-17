//! `RdpClient` methods: settings application, connection, the event loop,
//! clipboard and display requests, input, and native teardown.

use std::ffi::CString;

use std::ptr::{self, NonNull};
use std::sync::{Arc, Mutex, PoisonError};
use zeroize::Zeroize;

use crate::callbacks::{client_free, client_new};
use crate::clipboard::ClipboardChannel;
use crate::{
    AbortHandle, CallbackState, ChannelOptions, ClientCallbacks, ClientConfig, ClientError, ClipboardOffer,
    ConnectError, ContextPtr, DEVICE_SCALE_FACTOR, DisplayControl, DisplayLayout, DisplayOutcome,
    DownloadError, DownloadEvent, EventHandle, FALSE, FORBIDDEN_REDIRECTIONS, LocalFileList,
    ORIENTATION_LANDSCAPE, ProcessOutcome, RdpClient, RemoteFileList, RmContext, SecurityMode, TRUE,
    WakeHandle, clipboard_feature_mask, cstr_to_string, init_sockets, physical_size_mm, quiet_freerdp_logs,
    sys,
};

impl RdpClient {
    /// Creates a client and applies the configuration.
    pub fn new(config: &ClientConfig<'_>, callbacks: Box<dyn ClientCallbacks>) -> Result<Self, ClientError> {
        quiet_freerdp_logs();
        init_sockets()?;
        // SAFETY: a zeroed RDP_CLIENT_ENTRY_POINTS is a valid "all callbacks
        // null" value; we then fill the fields FreeRDP reads.
        let mut entry: sys::RDP_CLIENT_ENTRY_POINTS = unsafe { std::mem::zeroed() };
        entry.Size = u32::try_from(std::mem::size_of::<sys::RDP_CLIENT_ENTRY_POINTS>())
            .map_err(|_| ClientError::ContextCreation)?;
        entry.Version = sys::RDP_CLIENT_INTERFACE_VERSION;
        entry.ContextSize =
            u32::try_from(std::mem::size_of::<RmContext>()).map_err(|_| ClientError::ContextCreation)?;
        entry.ClientNew = Some(client_new);
        entry.ClientFree = Some(client_free);

        // SAFETY: `entry` is fully initialized; FreeRDP copies what it needs.
        let raw = unsafe { sys::freerdp_client_context_new(&entry) };
        let context = NonNull::new(raw.cast::<RmContext>()).ok_or(ClientError::ContextCreation)?;

        let state = Box::into_raw(Box::new(CallbackState {
            callbacks,
            certificate_rejected: false,
            gateway_certificate_rejected: false,
            credentials_required: false,
            gateway_credentials_required: false,
            channel_policy_violation: false,
            channels_checked: false,
        }));
        let display = Arc::new(DisplayControl::default());
        let clipboard = Arc::new(ClipboardChannel::new(config.options.files_enabled()));
        // SAFETY: the context was allocated with ContextSize =
        // size_of::<RmContext>(), so our fields are in bounds. `display` and
        // `clipboard` outlive the context (see `RdpClient`). No callback runs
        // before `connect`.
        unsafe {
            let rm = context.as_ptr();
            (*rm).owner = state;
            (*rm).display = Arc::as_ptr(&display);
            (*rm).clipboard = Arc::as_ptr(&clipboard);
            (*rm).options = config.options;
        }

        // SAFETY: CreateEventA with null attributes/name creates an
        // anonymous manual-reset event.
        let event = unsafe { sys::CreateEventA(ptr::null_mut(), TRUE, FALSE, ptr::null()) };
        let abort = AbortHandle(Arc::new(Mutex::new(Some(ContextPtr(raw)))));
        let mut client = Self {
            context,
            state,
            display,
            clipboard,
            options: config.options,
            wake: WakeHandle(Arc::new(EventHandle(event))),
            abort,
            connected: false,
            pressed_keys: Vec::new(),
            pressed_buttons: 0,
            _not_send: std::marker::PhantomData,
        };
        if event.is_null() {
            return Err(ClientError::Event);
        }
        client.configure(config)?;
        Ok(client)
    }

    pub(super) fn rdp_context(&self) -> *mut sys::rdpContext {
        // `common.context` is the first field of rdpClientContext, itself
        // the first field of RmContext (repr(C)).
        self.context.as_ptr().cast::<sys::rdpContext>()
    }

    fn configure(&mut self, config: &ClientConfig<'_>) -> Result<(), ClientError> {
        use sys::*;
        // SAFETY: the context is alive; settings belong to it.
        let settings = unsafe { (*self.rdp_context()).settings };
        if settings.is_null() {
            return Err(ClientError::Settings);
        }
        let set_str = |key: FreeRDP_Settings_Keys_String, value: &str| -> Result<(), ClientError> {
            let value = CString::new(value).map_err(|err| {
                err.into_vec().zeroize();
                ClientError::InvalidString
            })?;
            // SAFETY: valid settings pointer and NUL-terminated string,
            // which FreeRDP copies.
            let ok = unsafe { freerdp_settings_set_string(settings, key, value.as_ptr()) } != FALSE;
            // The value may be a password: wipe this copy (SECURITY.md).
            value.into_bytes_with_nul().zeroize();
            if !ok {
                return Err(ClientError::Settings);
            }
            Ok(())
        };
        let set_u32 = |key: FreeRDP_Settings_Keys_UInt32, value: u32| -> Result<(), ClientError> {
            // SAFETY: valid settings pointer.
            if unsafe { freerdp_settings_set_uint32(settings, key, value) } == FALSE {
                return Err(ClientError::Settings);
            }
            Ok(())
        };
        let set_bool = |key: FreeRDP_Settings_Keys_Bool, value: bool| -> Result<(), ClientError> {
            // SAFETY: valid settings pointer.
            if unsafe { freerdp_settings_set_bool(settings, key, sys::BOOL::from(value)) } == FALSE {
                return Err(ClientError::Settings);
            }
            Ok(())
        };

        set_str(FreeRDP_Settings_Keys_String_FreeRDP_ServerHostname, config.host)?;
        set_u32(
            FreeRDP_Settings_Keys_UInt32_FreeRDP_ServerPort,
            u32::from(config.port),
        )?;
        if !config.username.is_empty() {
            set_str(FreeRDP_Settings_Keys_String_FreeRDP_Username, config.username)?;
        }
        if !config.password.is_empty() {
            set_str(FreeRDP_Settings_Keys_String_FreeRDP_Password, config.password)?;
        }
        if !config.domain.is_empty() {
            set_str(FreeRDP_Settings_Keys_String_FreeRDP_Domain, config.domain)?;
        }
        set_str(FreeRDP_Settings_Keys_String_FreeRDP_ConfigPath, config.config_dir)?;
        set_u32(FreeRDP_Settings_Keys_UInt32_FreeRDP_DesktopWidth, config.width)?;
        set_u32(FreeRDP_Settings_Keys_UInt32_FreeRDP_DesktopHeight, config.height)?;
        set_u32(FreeRDP_Settings_Keys_UInt32_FreeRDP_ColorDepth, 32)?;
        set_u32(
            FreeRDP_Settings_Keys_UInt32_FreeRDP_TcpConnectTimeout,
            config.tcp_timeout_ms,
        )?;

        // Security layer: legacy RDP security is never allowed.
        let (nla, tls) = match config.security {
            SecurityMode::Negotiate => (true, true),
            SecurityMode::Nla => (true, false),
            SecurityMode::Tls => (false, true),
        };
        set_bool(FreeRDP_Settings_Keys_Bool_FreeRDP_NegotiateSecurityLayer, true)?;
        set_bool(FreeRDP_Settings_Keys_Bool_FreeRDP_NlaSecurity, nla)?;
        set_bool(FreeRDP_Settings_Keys_Bool_FreeRDP_TlsSecurity, tls)?;
        set_bool(FreeRDP_Settings_Keys_Bool_FreeRDP_RdpSecurity, false)?;
        set_bool(FreeRDP_Settings_Keys_Bool_FreeRDP_ExtSecurity, false)?;
        set_bool(FreeRDP_Settings_Keys_Bool_FreeRDP_UseRdpSecurityLayer, false)?;

        // Certificates: always validated, never auto-accepted.
        set_bool(FreeRDP_Settings_Keys_Bool_FreeRDP_IgnoreCertificate, false)?;
        set_bool(FreeRDP_Settings_Keys_Bool_FreeRDP_AutoAcceptCertificate, false)?;
        set_bool(FreeRDP_Settings_Keys_Bool_FreeRDP_AutoDenyCertificate, false)?;

        // Device redirection is never enabled (drives, printers, smart
        // cards, ports, WebAuthn, microphone). `DeviceRedirection` starts
        // off; FreeRDP's channel loader turns it back on when the sound
        // channel or the heartbeat/auto-detect PDUs need `rdpdr`, with an
        // empty device list (checked by `load_channels`).
        for key in FORBIDDEN_REDIRECTIONS {
            set_bool(key, false)?;
        }
        for key in [
            FreeRDP_Settings_Keys_Bool_FreeRDP_DeviceRedirection,
            FreeRDP_Settings_Keys_Bool_FreeRDP_SupportMultitransport,
            FreeRDP_Settings_Keys_Bool_FreeRDP_RemoteFxCodec,
            // Reconnection is an explicit user action (ADR 0008).
            FreeRDP_Settings_Keys_Bool_FreeRDP_AutoReconnectionEnabled,
            // No hardware video decoding is relied upon (ADR 0012).
            FreeRDP_Settings_Keys_Bool_FreeRDP_GfxH264,
            FreeRDP_Settings_Keys_Bool_FreeRDP_GfxAVC444,
            FreeRDP_Settings_Keys_Bool_FreeRDP_GfxAVC444v2,
            // No persistent bitmap cache: it would write fragments of the
            // remote screen to disk (also used by the graphics pipeline).
            FreeRDP_Settings_Keys_Bool_FreeRDP_BitmapCachePersistEnabled,
        ] {
            set_bool(key, false)?;
        }
        set_bool(FreeRDP_Settings_Keys_Bool_FreeRDP_SoftwareGdi, true)?;

        // RD Gateway (ADR 0024): only when the profile has one, always used
        // (never bypassed for local addresses). Its certificate goes
        // through `VerifyCertificateEx` like the server's.
        set_bool(
            FreeRDP_Settings_Keys_Bool_FreeRDP_GatewayEnabled,
            config.gateway.is_some(),
        )?;
        if let Some(gateway) = config.gateway {
            set_str(FreeRDP_Settings_Keys_String_FreeRDP_GatewayHostname, gateway.host)?;
            set_u32(
                FreeRDP_Settings_Keys_UInt32_FreeRDP_GatewayPort,
                u32::from(gateway.port),
            )?;
            set_u32(
                FreeRDP_Settings_Keys_UInt32_FreeRDP_GatewayUsageMethod,
                TSC_PROXY_MODE_DIRECT,
            )?;
            set_bool(FreeRDP_Settings_Keys_Bool_FreeRDP_GatewayBypassLocal, false)?;
            set_bool(
                FreeRDP_Settings_Keys_Bool_FreeRDP_GatewayUseSameCredentials,
                gateway.use_session_credentials,
            )?;
            // FreeRDP does not copy the session's credentials by itself
            // (its command line client does): an empty gateway user name or
            // password makes it call `AuthenticateEx`.
            let (username, password, domain) = if gateway.use_session_credentials {
                (config.username, config.password, config.domain)
            } else {
                (gateway.username, gateway.password, "")
            };
            for (key, value) in [
                (FreeRDP_Settings_Keys_String_FreeRDP_GatewayUsername, username),
                (FreeRDP_Settings_Keys_String_FreeRDP_GatewayPassword, password),
                (FreeRDP_Settings_Keys_String_FreeRDP_GatewayDomain, domain),
            ] {
                if !value.is_empty() {
                    set_str(key, value)?;
                }
            }
        }

        // Opt-in channels (ADR 0012).
        let options = config.options;
        set_bool(
            FreeRDP_Settings_Keys_Bool_FreeRDP_SupportGraphicsPipeline,
            options.graphics_pipeline,
        )?;
        set_bool(FreeRDP_Settings_Keys_Bool_FreeRDP_AudioPlayback, options.audio)?;
        set_bool(
            FreeRDP_Settings_Keys_Bool_FreeRDP_RedirectClipboard,
            options.clipboard,
        )?;
        set_u32(
            FreeRDP_Settings_Keys_UInt32_FreeRDP_ClipboardFeatureMask,
            clipboard_feature_mask(options),
        )?;

        // Channel threading (ADR 0012): dynamic channels and the clipboard
        // channel are processed on this client's thread inside
        // `freerdp_check_event_handles`. The sound channel keeps its own
        // playback thread (`SynchronousStaticChannels` off), which never
        // calls into this crate.
        set_bool(
            FreeRDP_Settings_Keys_Bool_FreeRDP_SynchronousDynamicChannels,
            true,
        )?;
        set_bool(
            FreeRDP_Settings_Keys_Bool_FreeRDP_SynchronousStaticChannels,
            false,
        )?;
        set_u32(
            FreeRDP_Settings_Keys_UInt32_FreeRDP_ThreadingFlags,
            sys::THREADING_FLAGS_DISABLE_THREADS,
        )?;

        // Dynamic resolution (ADR 0011): the Display Control dynamic
        // channel lets the client ask for a new desktop size; the server
        // answers with a desktop resize. It carries no client data besides
        // the requested layout.
        set_bool(FreeRDP_Settings_Keys_Bool_FreeRDP_SupportDynamicChannels, true)?;
        set_bool(FreeRDP_Settings_Keys_Bool_FreeRDP_SupportDisplayControl, true)?;
        set_bool(FreeRDP_Settings_Keys_Bool_FreeRDP_DesktopResize, true)?;
        Ok(())
    }

    /// Handle to abort a connection attempt from another thread.
    pub fn abort_handle(&self) -> AbortHandle {
        self.abort.clone()
    }

    /// Handle to wake [`RdpClient::process`] from another thread.
    pub fn wake_handle(&self) -> WakeHandle {
        self.wake.clone()
    }

    pub(super) fn state(&self) -> &CallbackState {
        // SAFETY: `state` is valid until drop; no callback runs now (we are
        // on the client thread and not inside a FreeRDP call, and `&self`
        // prevents one from starting while the reference lives).
        unsafe { &*self.state }
    }

    fn last_error(&self) -> (u32, String) {
        // SAFETY: the context is alive.
        let code = unsafe { sys::freerdp_get_last_error(self.rdp_context()) };
        // SAFETY: returns a static string for any code.
        let name = unsafe { cstr_to_string(sys::freerdp_get_last_error_name(code)) };
        (code, name)
    }

    /// Connects (blocking: TCP, TLS, NLA). Callbacks may run meanwhile.
    pub fn connect(&mut self) -> Result<(), ConnectError> {
        // SAFETY: the context and its instance are alive.
        let ok = unsafe { sys::freerdp_connect((*self.rdp_context()).instance) };
        if ok == FALSE {
            let (code, name) = self.last_error();
            let state = self.state();
            return Err(ConnectError {
                code,
                name,
                certificate_rejected: state.certificate_rejected,
                gateway_certificate_rejected: state.gateway_certificate_rejected,
                credentials_required: state.credentials_required,
                gateway_credentials_required: state.gateway_credentials_required,
                channel_policy_violation: state.channel_policy_violation,
            });
        }
        self.connected = true;
        Ok(())
    }

    /// Optional channels requested for this client.
    pub fn options(&self) -> ChannelOptions {
        self.options
    }

    /// Offers local text to the server's clipboard (announced now if the
    /// clipboard channel is ready, otherwise as soon as it is).
    pub fn offer_clipboard_text(&mut self, text: &str) -> ClipboardOffer {
        if !self.options.clipboard {
            return ClipboardOffer::Disabled;
        }
        self.clipboard.offer(text)
    }

    /// Latest text copied on the server, if new text arrived since the last
    /// call. Bounded by [`MAX_CLIPBOARD_TEXT_BYTES`](crate::MAX_CLIPBOARD_TEXT_BYTES); never contains NUL.
    pub fn take_clipboard_text(&mut self) -> Option<String> {
        if !self.options.clipboard {
            return None;
        }
        self.clipboard.take_incoming()
    }

    /// Offers local files to the server's clipboard (announced now if the
    /// clipboard channel is ready, otherwise as soon as it is). The server
    /// reads them only while this offer is current.
    pub fn offer_clipboard_files(&mut self, files: LocalFileList) -> ClipboardOffer {
        if !self.options.files_enabled() {
            return ClipboardOffer::Disabled;
        }
        self.clipboard.offer_files(files)
    }

    /// The server's clipboard files when they changed since the last call
    /// (`Some(None)`: it no longer holds files). Names are validated.
    pub fn take_remote_files(&mut self) -> Option<Option<RemoteFileList>> {
        if !self.options.files_enabled() {
            return None;
        }
        self.clipboard.take_remote_files()
    }

    /// Starts copying the files on the server's clipboard into
    /// `destination` (never overwriting anything). Progress and outcome are
    /// reported by [`RdpClient::take_download_event`].
    pub fn save_remote_files(&mut self, destination: &std::path::Path) -> Result<(), DownloadError> {
        if !self.options.files_enabled() {
            return Err(DownloadError::Interrupted);
        }
        self.clipboard.start_download(destination)
    }

    /// Stops the copy of the server's files (completed files are kept).
    pub fn cancel_file_download(&mut self) {
        self.clipboard.cancel_download();
    }

    /// Latest progress or outcome of the copy of the server's files.
    pub fn take_download_event(&mut self) -> Option<DownloadEvent> {
        self.clipboard.take_download_event()
    }

    /// Waits up to `timeout_ms` for network events or a wake-up and
    /// processes them (frames are delivered through the callbacks).
    pub fn process(&mut self, timeout_ms: u32) -> ProcessOutcome {
        const MAX: usize = sys::MAXIMUM_WAIT_OBJECTS as usize;
        let mut handles: [sys::HANDLE; MAX] = [ptr::null_mut(); MAX];
        let ctx = self.rdp_context();
        // SAFETY: `handles` has room for MAX-1 entries as declared.
        let count =
            unsafe { sys::freerdp_get_event_handles(ctx, handles.as_mut_ptr(), (MAX - 1) as u32) } as usize;
        if count == 0 || count >= MAX {
            return ProcessOutcome::Disconnected(Some(self.last_error().1));
        }
        handles[count] = (self.wake.0).0;
        // SAFETY: `handles[..=count]` are valid handles.
        let status =
            unsafe { sys::WaitForMultipleObjects((count + 1) as u32, handles.as_ptr(), FALSE, timeout_ms) };
        if status == sys::RM_WAIT_FAILED {
            return ProcessOutcome::Disconnected(Some("WAIT_FAILED".to_owned()));
        }
        // SAFETY: valid event handle.
        unsafe {
            sys::ResetEvent((self.wake.0).0);
        }
        // SAFETY: the context is alive; callbacks run on this thread.
        let ok = unsafe { sys::freerdp_check_event_handles(ctx) };
        // SAFETY: the context is alive.
        let shall_disconnect = unsafe { sys::freerdp_shall_disconnect_context(ctx) } != FALSE;
        if ok == FALSE || shall_disconnect {
            let (code, name) = self.last_error();
            return ProcessOutcome::Disconnected((code != 0).then_some(name));
        }
        ProcessOutcome::Running
    }

    /// Whether the server accepts dynamic resolution requests.
    pub fn display_control_ready(&self) -> bool {
        self.connected && self.display.is_ready()
    }

    /// Asks the server to change the desktop size (single monitor).
    pub fn send_display_layout(&mut self, layout: DisplayLayout) -> DisplayOutcome {
        if !self.display_control_ready() {
            return DisplayOutcome::NotReady;
        }
        let channel = self
            .display
            .channel
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(disp) = channel.as_ref() else {
            return DisplayOutcome::NotReady;
        };
        let disp = disp.0.as_ptr();
        // SAFETY: the interface is valid while it is stored in the channel
        // slot, which stays locked for the whole call.
        let Some(send) = (unsafe { (*disp).SendMonitorLayout }) else {
            return DisplayOutcome::Failed;
        };
        let scale = layout.scale_percent.clamp(100, 500);
        let mut monitor = sys::DISPLAY_CONTROL_MONITOR_LAYOUT {
            Flags: sys::DISPLAY_CONTROL_MONITOR_PRIMARY,
            Left: 0,
            Top: 0,
            Width: layout.width,
            Height: layout.height,
            PhysicalWidth: physical_size_mm(layout.width, scale),
            PhysicalHeight: physical_size_mm(layout.height, scale),
            Orientation: ORIENTATION_LANDSCAPE,
            DesktopScaleFactor: scale,
            DeviceScaleFactor: DEVICE_SCALE_FACTOR,
        };
        // SAFETY: `disp` is valid (see above) and `monitor` is one
        // initialized layout that FreeRDP only reads during the call.
        let status = unsafe { send(disp, 1, &mut monitor) };
        if status == sys::CHANNEL_RC_OK {
            DisplayOutcome::Sent
        } else {
            DisplayOutcome::Failed
        }
    }

    fn input(&self) -> *mut sys::rdpInput {
        // SAFETY: the context is alive.
        unsafe { (*self.rdp_context()).input }
    }

    /// Sends a scancode key event.
    pub fn send_key(&mut self, scancode: u8, extended: bool, down: bool) {
        if !self.connected || self.input().is_null() {
            return;
        }
        let code = u32::from(scancode) | if extended { sys::KBD_FLAGS_EXTENDED } else { 0 };
        let repeat = down && self.pressed_keys.contains(&(scancode, extended));
        if down && !repeat {
            self.pressed_keys.push((scancode, extended));
        } else if !down {
            self.pressed_keys.retain(|k| *k != (scancode, extended));
        }
        // SAFETY: connected client, valid input pointer.
        unsafe {
            sys::freerdp_input_send_keyboard_event_ex(
                self.input(),
                sys::BOOL::from(down),
                sys::BOOL::from(repeat),
                code,
            );
        }
    }

    /// Sends a Unicode key event.
    pub fn send_unicode(&mut self, code: u16, down: bool) {
        if !self.connected || self.input().is_null() {
            return;
        }
        let flags = if down { 0 } else { sys::KBD_FLAGS_RELEASE as u16 };
        // SAFETY: connected client, valid input pointer.
        unsafe {
            sys::freerdp_input_send_unicode_keyboard_event(self.input(), flags, code);
        }
    }

    /// Sends a raw pointer event (`PTR_FLAGS_*`).
    pub fn send_mouse(&mut self, flags: u16, x: u16, y: u16) {
        if !self.connected || self.input().is_null() {
            return;
        }
        let buttons = (sys::PTR_FLAGS_BUTTON1 | sys::PTR_FLAGS_BUTTON2 | sys::PTR_FLAGS_BUTTON3) as u16;
        if flags & buttons != 0 {
            if flags & sys::PTR_FLAGS_DOWN as u16 != 0 {
                self.pressed_buttons |= flags & buttons;
            } else {
                self.pressed_buttons &= !(flags & buttons);
            }
        }
        // SAFETY: connected client, valid input pointer.
        unsafe {
            sys::freerdp_input_send_mouse_event(self.input(), flags, x, y);
        }
    }

    /// Releases every pressed key and mouse button.
    pub fn release_all(&mut self) {
        for (scancode, extended) in std::mem::take(&mut self.pressed_keys) {
            self.send_key(scancode, extended, false);
        }
        for button in [
            sys::PTR_FLAGS_BUTTON1,
            sys::PTR_FLAGS_BUTTON2,
            sys::PTR_FLAGS_BUTTON3,
        ] {
            let button = button as u16;
            if self.pressed_buttons & button != 0 {
                self.send_mouse(button, 0, 0);
            }
        }
    }
}

impl Drop for RdpClient {
    fn drop(&mut self) {
        // 1. Forbid further aborts from other threads.
        self.abort.0.lock().unwrap_or_else(PoisonError::into_inner).take();
        let ctx = self.rdp_context();
        // SAFETY: the context is alive until freed below; disconnect runs
        // PostDisconnect (which frees the GDI) on this thread.
        unsafe {
            let instance = (*ctx).instance;
            if self.connected && !instance.is_null() {
                sys::freerdp_disconnect(instance);
            }
            if !(*ctx).gdi.is_null() && !instance.is_null() {
                sys::gdi_free(instance);
            }
            // 2. Detach our state so no late callback can reach it.
            (*self.context.as_ptr()).owner = ptr::null_mut();
            // 3. Free the native context.
            sys::freerdp_client_context_free(ctx);
            // 4. Free our state (no native object references it anymore).
            drop(Box::from_raw(self.state));
        }
    }
}
