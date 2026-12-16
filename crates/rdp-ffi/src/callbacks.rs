//! FreeRDP callbacks: instance setup, channel loading and policy check,
//! channel connection events, certificate verification and painting.

use std::ffi::{CStr, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{self, NonNull};
use std::sync::atomic::Ordering;

use crate::clipboard::ClipboardChannel;
use crate::{
    CERT_ACCEPT_TEMPORARILY, CERT_REJECT, CallbackState, CertificateInfo, DisplayControl, FALSE,
    FORBIDDEN_REDIRECTIONS, FrameUpdate, LoadedChannelSettings, PIXEL_FORMAT_BGRA32, RmContext, TRUE,
    check_channel_policy, cstr_to_string, pointer, sys,
};

/// # Safety
/// `context` must be a context created by `RdpClient::new`.
pub(super) unsafe fn state_of(context: *mut sys::rdpContext) -> Option<&'static mut CallbackState> {
    if context.is_null() {
        return None;
    }
    // SAFETY: the context was allocated with our layout; `owner` is either
    // null or a live Box pointer (see the lifetime rules above). The
    // 'static lifetime is confined to the callback's duration.
    unsafe {
        let owner = (*context.cast::<RmContext>()).owner;
        owner.as_mut()
    }
}

pub(super) fn guard<R>(fallback: R, f: impl FnOnce() -> R) -> R {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
}

pub(super) unsafe extern "C" fn client_new(
    instance: *mut sys::freerdp,
    _context: *mut sys::rdpContext,
) -> sys::BOOL {
    guard(FALSE, || {
        if instance.is_null() {
            return FALSE;
        }
        // SAFETY: FreeRDP passes a valid instance.
        unsafe {
            (*instance).PreConnect = Some(pre_connect);
            (*instance).PostConnect = Some(post_connect);
            (*instance).PostDisconnect = Some(post_disconnect);
            (*instance).AuthenticateEx = Some(authenticate_ex);
            (*instance).VerifyCertificateEx = Some(verify_certificate_ex);
            (*instance).VerifyChangedCertificateEx = Some(verify_changed_certificate_ex);
            // Replaces `freerdp_client_load_channels` (set by FreeRDP just
            // before calling ClientNew) with a wrapper that calls it and then
            // enforces the redirection policy.
            (*instance).LoadChannels = Some(load_channels);
        }
        TRUE
    })
}

pub(super) unsafe extern "C" fn client_free(_instance: *mut sys::freerdp, _context: *mut sys::rdpContext) {}

/// # Safety
/// `settings` must be a valid settings object.
unsafe fn loaded_channel_settings(settings: *const sys::rdpSettings) -> LoadedChannelSettings {
    // SAFETY: guaranteed by the caller; the getters only read.
    unsafe {
        let get_bool = |key| sys::freerdp_settings_get_bool(settings, key) != FALSE;
        let get_u32 = |key| sys::freerdp_settings_get_uint32(settings, key);
        LoadedChannelSettings {
            forbidden_redirection: FORBIDDEN_REDIRECTIONS.into_iter().any(get_bool),
            device_count: get_u32(sys::FreeRDP_Settings_Keys_UInt32_FreeRDP_DeviceCount),
            clipboard: get_bool(sys::FreeRDP_Settings_Keys_Bool_FreeRDP_RedirectClipboard),
            clipboard_feature_mask: get_u32(sys::FreeRDP_Settings_Keys_UInt32_FreeRDP_ClipboardFeatureMask),
            audio_playback: get_bool(sys::FreeRDP_Settings_Keys_Bool_FreeRDP_AudioPlayback),
            graphics_pipeline: get_bool(sys::FreeRDP_Settings_Keys_Bool_FreeRDP_SupportGraphicsPipeline),
        }
    }
}

/// `LoadChannels` callback: FreeRDP's own loader, then the redirection
/// policy check. Runs inside `freerdp_connect` (after PreConnect, before any
/// network traffic) and again if FreeRDP reloads the channels.
unsafe extern "C" fn load_channels(instance: *mut sys::freerdp) -> sys::BOOL {
    guard(FALSE, || {
        // SAFETY: FreeRDP passes a valid instance whose context has our
        // layout; settings belong to the context.
        unsafe {
            let Some(context) = instance.as_ref().map(|i| i.context).filter(|c| !c.is_null()) else {
                return FALSE;
            };
            if sys::freerdp_client_load_channels(instance) == FALSE {
                return FALSE;
            }
            let settings = (*context).settings;
            if settings.is_null() {
                return FALSE;
            }
            let options = (*context.cast::<RmContext>()).options;
            let verdict = check_channel_policy(loaded_channel_settings(settings), options);
            if let Some(state) = state_of(context) {
                state.channel_policy_violation = verdict.is_err();
                state.channels_checked = verdict.is_ok();
            }
            if verdict.is_ok() { TRUE } else { FALSE }
        }
    })
}

unsafe extern "C" fn pre_connect(instance: *mut sys::freerdp) -> sys::BOOL {
    guard(FALSE, || {
        // SAFETY: FreeRDP passes a valid instance whose context owns the
        // pub/sub hub. The handlers have the signature FreeRDP's
        // `pChannelConnectedEventHandler`/`pChannelDisconnectedEventHandler`
        // expect; PubSub_Subscribe reads each one as a variadic pointer.
        unsafe {
            let Some(context) = instance.as_ref().and_then(|i| i.context.as_ref()) else {
                return FALSE;
            };
            let connected: unsafe extern "C" fn(*mut c_void, *const sys::ChannelConnectedEventArgs) =
                on_channel_connected;
            let disconnected: unsafe extern "C" fn(*mut c_void, *const sys::ChannelDisconnectedEventArgs) =
                on_channel_disconnected;
            // A failed subscription only disables dynamic resolution.
            let _ = sys::PubSub_Subscribe(context.pubSub, c"ChannelConnected".as_ptr(), connected);
            let _ = sys::PubSub_Subscribe(context.pubSub, c"ChannelDisconnected".as_ptr(), disconnected);
        }
        TRUE
    })
}

/// # Safety
/// `context` must be null or a context created by `RdpClient::new`.
unsafe fn display_of(context: *mut c_void) -> Option<&'static DisplayControl> {
    // SAFETY: the context has our layout; `display` points to an Arc that
    // outlives the context. The 'static lifetime is confined to the
    // callback's duration.
    unsafe {
        let context = context.cast::<RmContext>().as_ref()?;
        context.display.as_ref()
    }
}

/// # Safety
/// `context` must be null or a context created by `RdpClient::new`.
unsafe fn clipboard_of(context: *mut c_void) -> Option<&'static ClipboardChannel> {
    // SAFETY: as `display_of`.
    unsafe {
        let context = context.cast::<RmContext>().as_ref()?;
        context.clipboard.as_ref()
    }
}

/// Channels this crate attaches to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KnownChannel {
    Display,
    Graphics,
    Clipboard,
}

/// # Safety
/// `name` must be null or a valid NUL-terminated string.
pub(super) unsafe fn known_channel(name: *const c_char) -> Option<KnownChannel> {
    if name.is_null() {
        return None;
    }
    // SAFETY: guaranteed by the caller.
    let name = unsafe { CStr::from_ptr(name) }.to_bytes_with_nul();
    if name == sys::DISP_DVC_CHANNEL_NAME {
        Some(KnownChannel::Display)
    } else if name == sys::RDPGFX_DVC_CHANNEL_NAME {
        Some(KnownChannel::Graphics)
    } else if name == sys::CLIPRDR_SVC_CHANNEL_NAME {
        Some(KnownChannel::Clipboard)
    } else {
        None
    }
}

/// Connects FreeRDP's graphics pipeline channel to the GDI, as FreeRDP's
/// common client does (`freerdp_client_OnChannelConnectedEventHandler`).
///
/// # Safety
/// `context` must be a live context created by `RdpClient::new` and `gfx`
/// the rdpgfx interface FreeRDP passed with the event.
unsafe fn attach_graphics(context: *mut c_void, gfx: *mut sys::RdpgfxClientContext) {
    // SAFETY: guaranteed by the caller; pointers are checked before use.
    unsafe {
        let Some(rm) = context.cast::<RmContext>().as_ref() else {
            return;
        };
        if !rm.options.graphics_pipeline || gfx.is_null() || rm.gfx_attached.load(Ordering::SeqCst) {
            return;
        }
        let gdi = rm.common.context.gdi;
        if gdi.is_null() {
            return;
        }
        if sys::gdi_graphics_pipeline_init(gdi, gfx) != FALSE {
            rm.gfx_attached.store(true, Ordering::SeqCst);
            return;
        }
        // Initialisation failed (allocation failure) after FreeRDP may have
        // installed its handlers and created codecs, but possibly before it
        // initialised the channel's lock, so `gdi_graphics_pipeline_uninit`
        // cannot be used. Remove the handlers (the channel calls them through
        // null-checking macros), release the codecs, detach the GDI and stop
        // the session rather than letting PDUs reach a half-initialised
        // state.
        clear_graphics_handlers(gfx);
        (*gdi).gfx = ptr::null_mut();
        (*gfx).custom = ptr::null_mut();
        if !(*gfx).codecs.is_null() {
            sys::freerdp_client_codecs_free((*gfx).codecs);
            (*gfx).codecs = ptr::null_mut();
        }
        sys::freerdp_abort_connect_context(context.cast());
    }
}

/// Removes the handlers `gdi_graphics_pipeline_init_ex` installs.
///
/// # Safety
/// `gfx` must be a valid rdpgfx interface.
unsafe fn clear_graphics_handlers(gfx: *mut sys::RdpgfxClientContext) {
    // SAFETY: guaranteed by the caller.
    let gfx = unsafe { &mut *gfx };
    gfx.ResetGraphics = None;
    gfx.StartFrame = None;
    gfx.EndFrame = None;
    gfx.SurfaceCommand = None;
    gfx.DeleteEncodingContext = None;
    gfx.CreateSurface = None;
    gfx.DeleteSurface = None;
    gfx.SolidFill = None;
    gfx.SurfaceToSurface = None;
    gfx.SurfaceToCache = None;
    gfx.CacheToSurface = None;
    gfx.CacheImportReply = None;
    gfx.ImportCacheEntry = None;
    gfx.ExportCacheEntry = None;
    gfx.EvictCacheEntry = None;
    gfx.MapSurfaceToOutput = None;
    gfx.MapSurfaceToWindow = None;
    gfx.MapSurfaceToScaledOutput = None;
    gfx.MapSurfaceToScaledWindow = None;
    gfx.UpdateSurfaces = None;
    gfx.MapWindowForSurface = None;
    gfx.UnmapWindowForSurface = None;
    gfx.UpdateSurfaceArea = None;
}

/// # Safety
/// As [`attach_graphics`].
unsafe fn detach_graphics(context: *mut c_void, gfx: *mut sys::RdpgfxClientContext) {
    // SAFETY: guaranteed by the caller; `gdi_graphics_pipeline_uninit`
    // accepts a null GDI (already freed) and only runs after a successful
    // init.
    unsafe {
        let Some(rm) = context.cast::<RmContext>().as_ref() else {
            return;
        };
        if gfx.is_null() || !rm.gfx_attached.swap(false, Ordering::SeqCst) {
            return;
        }
        sys::gdi_graphics_pipeline_uninit(rm.common.context.gdi, gfx);
    }
}

unsafe extern "C" fn on_channel_connected(
    context: *mut c_void,
    event: *const sys::ChannelConnectedEventArgs,
) {
    guard((), || {
        // SAFETY: FreeRDP raises the event with its rdpContext (ours) and a
        // valid event; `pInterface` is the channel's client interface
        // (DispClientContext, RdpgfxClientContext or CliprdrClientContext),
        // valid until ChannelDisconnected.
        unsafe {
            let Some(event) = event.as_ref() else {
                return;
            };
            match known_channel(event.name) {
                Some(KnownChannel::Display) => {
                    let Some(display) = display_of(context) else {
                        return;
                    };
                    let Some(disp) = NonNull::new(event.pInterface.cast::<sys::DispClientContext>()) else {
                        return;
                    };
                    (*disp.as_ptr()).custom = ptr::from_ref(display).cast_mut().cast();
                    (*disp.as_ptr()).DisplayControlCaps = Some(on_display_control_caps);
                    display.open(disp);
                }
                Some(KnownChannel::Graphics) => {
                    attach_graphics(context, event.pInterface.cast());
                }
                Some(KnownChannel::Clipboard) => {
                    let enabled = context
                        .cast::<RmContext>()
                        .as_ref()
                        .is_some_and(|rm| rm.options.clipboard);
                    let iface = NonNull::new(event.pInterface.cast::<sys::CliprdrClientContext>());
                    if let (true, Some(clipboard), Some(iface)) = (enabled, clipboard_of(context), iface) {
                        clipboard.attach(iface);
                    }
                }
                None => {}
            }
        }
    });
}

unsafe extern "C" fn on_channel_disconnected(
    context: *mut c_void,
    event: *const sys::ChannelDisconnectedEventArgs,
) {
    guard((), || {
        // SAFETY: see `on_channel_connected`.
        unsafe {
            let Some(event) = event.as_ref() else {
                return;
            };
            match known_channel(event.name) {
                Some(KnownChannel::Display) => {
                    if let Some(display) = display_of(context) {
                        display.close();
                    }
                }
                Some(KnownChannel::Graphics) => detach_graphics(context, event.pInterface.cast()),
                Some(KnownChannel::Clipboard) => {
                    if let Some(clipboard) = clipboard_of(context) {
                        clipboard.detach();
                    }
                }
                None => {}
            }
        }
    });
}

unsafe extern "C" fn on_display_control_caps(
    disp: *mut sys::DispClientContext,
    _max_monitors: u32,
    _max_area_factor_a: u32,
    _max_area_factor_b: u32,
) -> u32 {
    guard(sys::CHANNEL_RC_OK, || {
        // SAFETY: `custom` was set to our `DisplayControl` in
        // `on_channel_connected`; it outlives the channel.
        unsafe {
            if let Some(display) = disp
                .as_ref()
                .and_then(|d| d.custom.cast::<DisplayControl>().as_ref())
            {
                display.ready.store(true, Ordering::SeqCst);
            }
        }
        sys::CHANNEL_RC_OK
    })
}

unsafe extern "C" fn post_connect(instance: *mut sys::freerdp) -> sys::BOOL {
    guard(FALSE, || {
        // SAFETY: FreeRDP passes a valid, connected instance.
        unsafe {
            if instance.is_null() || sys::gdi_init(instance, PIXEL_FORMAT_BGRA32) == FALSE {
                return FALSE;
            }
            let context = (*instance).context;
            let update = (*context).update;
            if update.is_null() {
                return FALSE;
            }
            (*update).BeginPaint = Some(begin_paint);
            (*update).EndPaint = Some(end_paint);
            (*update).DesktopResize = Some(desktop_resize);
            pointer::register(context);
            let gdi = (*context).gdi;
            if let (false, Some(state)) = (gdi.is_null(), state_of(context)) {
                let width = u32::try_from((*gdi).width).unwrap_or(0);
                let height = u32::try_from((*gdi).height).unwrap_or(0);
                state.callbacks.on_resize(width, height);
            }
        }
        TRUE
    })
}

unsafe extern "C" fn post_disconnect(instance: *mut sys::freerdp) {
    guard((), || {
        if instance.is_null() {
            return;
        }
        // SAFETY: valid instance; gdi_free tolerates a missing GDI.
        unsafe {
            if !(*(*instance).context).gdi.is_null() {
                sys::gdi_free(instance);
            }
        }
    });
}

unsafe extern "C" fn authenticate_ex(
    instance: *mut sys::freerdp,
    _username: *mut *mut c_char,
    _password: *mut *mut c_char,
    _domain: *mut *mut c_char,
    reason: sys::rdp_auth_reason,
) -> sys::BOOL {
    // Credentials are collected by the application before connecting; no
    // interactive prompt happens inside FreeRDP.
    guard(FALSE, || {
        // SAFETY: valid instance and context.
        if let Some(state) = unsafe { instance.as_ref().and_then(|i| state_of(i.context)) } {
            if is_gateway_auth(reason) {
                state.gateway_credentials_required = true;
            } else {
                state.credentials_required = true;
            }
        }
        FALSE
    })
}

/// Whether FreeRDP asks for the RD Gateway's credentials.
pub(super) fn is_gateway_auth(reason: sys::rdp_auth_reason) -> bool {
    matches!(
        reason,
        sys::rdp_auth_reason_GW_AUTH_HTTP
            | sys::rdp_auth_reason_GW_AUTH_RDG
            | sys::rdp_auth_reason_GW_AUTH_RPC
    )
}

unsafe fn verify(instance: *mut sys::freerdp, info: CertificateInfo) -> u32 {
    // SAFETY: valid instance and context.
    let Some(state) = (unsafe { instance.as_ref().and_then(|i| state_of(i.context)) }) else {
        return CERT_REJECT;
    };
    let gateway = info.gateway;
    if state.callbacks.verify_certificate(info) {
        CERT_ACCEPT_TEMPORARILY
    } else {
        state.certificate_rejected = true;
        state.gateway_certificate_rejected = gateway;
        CERT_REJECT
    }
}

unsafe extern "C" fn verify_certificate_ex(
    instance: *mut sys::freerdp,
    _host: *const c_char,
    _port: u16,
    common_name: *const c_char,
    subject: *const c_char,
    issuer: *const c_char,
    fingerprint: *const c_char,
    flags: u32,
) -> u32 {
    guard(CERT_REJECT, || {
        // SAFETY: FreeRDP passes valid (or null) NUL-terminated strings.
        let info = unsafe {
            CertificateInfo {
                common_name: cstr_to_string(common_name),
                subject: cstr_to_string(subject),
                issuer: cstr_to_string(issuer),
                fingerprint: cstr_to_string(fingerprint),
                name_mismatch: flags & sys::RM_VERIFY_CERT_FLAG_MISMATCH != 0,
                changed: false,
                gateway: flags & sys::RM_VERIFY_CERT_FLAG_GATEWAY != 0,
            }
        };
        // SAFETY: see `verify`.
        unsafe { verify(instance, info) }
    })
}

unsafe extern "C" fn verify_changed_certificate_ex(
    instance: *mut sys::freerdp,
    _host: *const c_char,
    _port: u16,
    common_name: *const c_char,
    subject: *const c_char,
    issuer: *const c_char,
    new_fingerprint: *const c_char,
    _old_subject: *const c_char,
    _old_issuer: *const c_char,
    _old_fingerprint: *const c_char,
    flags: u32,
) -> u32 {
    guard(CERT_REJECT, || {
        // SAFETY: FreeRDP passes valid (or null) NUL-terminated strings.
        let info = unsafe {
            CertificateInfo {
                common_name: cstr_to_string(common_name),
                subject: cstr_to_string(subject),
                issuer: cstr_to_string(issuer),
                fingerprint: cstr_to_string(new_fingerprint),
                name_mismatch: flags & sys::RM_VERIFY_CERT_FLAG_MISMATCH != 0,
                changed: true,
                gateway: flags & sys::RM_VERIFY_CERT_FLAG_GATEWAY != 0,
            }
        };
        // SAFETY: see `verify`.
        unsafe { verify(instance, info) }
    })
}

/// # Safety
/// `context` must be a live context with an initialized GDI.
unsafe fn primary_invalid(context: *mut sys::rdpContext) -> Option<*mut sys::GDI_RGN> {
    // SAFETY: each pointer is checked before being dereferenced.
    unsafe {
        let gdi = context.as_ref()?.gdi.as_ref()?;
        let primary = gdi.primary.as_ref()?;
        let hdc = primary.hdc.as_ref()?;
        let hwnd = hdc.hwnd.as_ref()?;
        (!hwnd.invalid.is_null()).then_some(hwnd.invalid)
    }
}

unsafe extern "C" fn begin_paint(context: *mut sys::rdpContext) -> sys::BOOL {
    guard(FALSE, || {
        // SAFETY: called by FreeRDP with a live context after gdi_init.
        unsafe {
            if let Some(invalid) = primary_invalid(context) {
                (*invalid).null = TRUE;
                let hwnd = (*(*(*(*context).gdi).primary).hdc).hwnd;
                (*hwnd).ninvalid = 0;
            }
        }
        TRUE
    })
}

unsafe extern "C" fn end_paint(context: *mut sys::rdpContext) -> sys::BOOL {
    guard(FALSE, || {
        // SAFETY: called by FreeRDP with a live context after gdi_init; the
        // primary buffer holds `stride * height` bytes.
        unsafe {
            let Some(invalid) = primary_invalid(context) else {
                return TRUE;
            };
            if (*invalid).null != FALSE {
                return TRUE;
            }
            let gdi = &*(*context).gdi;
            let (Ok(width), Ok(height)) = (u32::try_from(gdi.width), u32::try_from(gdi.height)) else {
                return TRUE;
            };
            if gdi.primary_buffer.is_null() || width == 0 || height == 0 {
                return TRUE;
            }
            let stride = gdi.stride as usize;
            let data = std::slice::from_raw_parts(gdi.primary_buffer, stride * height as usize);
            let rect = &*invalid;
            let clamp = |v: i32| u32::try_from(v.max(0)).unwrap_or(0);
            let update = FrameUpdate {
                data,
                stride,
                width,
                height,
                dirty: (clamp(rect.x), clamp(rect.y), clamp(rect.w), clamp(rect.h)),
            };
            if let Some(state) = state_of(context) {
                state.callbacks.on_frame(update);
            }
        }
        TRUE
    })
}

unsafe extern "C" fn desktop_resize(context: *mut sys::rdpContext) -> sys::BOOL {
    guard(FALSE, || {
        // SAFETY: live context; settings and gdi belong to it.
        unsafe {
            let Some(ctx) = context.as_ref() else {
                return FALSE;
            };
            if ctx.gdi.is_null() || ctx.settings.is_null() {
                return FALSE;
            }
            let width = sys::freerdp_settings_get_uint32(
                ctx.settings,
                sys::FreeRDP_Settings_Keys_UInt32_FreeRDP_DesktopWidth,
            );
            let height = sys::freerdp_settings_get_uint32(
                ctx.settings,
                sys::FreeRDP_Settings_Keys_UInt32_FreeRDP_DesktopHeight,
            );
            if sys::gdi_resize(ctx.gdi, width, height) == FALSE {
                return FALSE;
            }
            if let Some(state) = state_of(context) {
                state.callbacks.on_resize(width, height);
            }
        }
        TRUE
    })
}
