//! Generates FreeRDP 3 bindings with bindgen from the system headers found
//! through pkg-config. Only the symbols the engine needs are allowlisted.

use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=wrapper.h");
    println!("cargo:rerun-if-changed=build.rs");

    let mut include_paths = Vec::new();
    // Conservative minimum: some settings used by the engine (e.g. WebAuthn
    // redirection) do not exist in early 3.x releases. Verified with 3.32.2.
    for (name, version) in [
        ("winpr3", "3.10"),
        ("freerdp3", "3.10"),
        ("freerdp-client3", "3.10"),
    ] {
        let lib = pkg_config::Config::new()
            .atleast_version(version)
            .probe(name)
            .unwrap_or_else(|err| {
                panic!(
                    "FreeRDP 3 development files are required ({name} >= {version}); \
                     see docs/BUILDING.md. pkg-config error: {err}"
                )
            });
        include_paths.extend(lib.include_paths);
    }

    let functions = [
        "freerdp_client_context_new",
        "freerdp_client_context_free",
        "freerdp_connect",
        "freerdp_disconnect",
        "freerdp_abort_connect_context",
        "freerdp_shall_disconnect_context",
        "freerdp_get_event_handles",
        "freerdp_check_event_handles",
        "freerdp_get_last_error",
        "freerdp_get_last_error_name",
        "freerdp_get_version_string",
        "freerdp_settings_set_string",
        "freerdp_settings_set_uint32",
        "freerdp_settings_set_bool",
        "freerdp_settings_get_bool",
        "freerdp_settings_get_uint32",
        "freerdp_settings_get_string",
        "freerdp_client_load_channels",
        "freerdp_client_codecs_free",
        "gdi_init",
        "gdi_free",
        "gdi_resize",
        "gdi_graphics_pipeline_init",
        "gdi_graphics_pipeline_uninit",
        "graphics_register_pointer",
        "freerdp_image_copy_from_pointer_data",
        "freerdp_input_send_keyboard_event_ex",
        "freerdp_input_send_unicode_keyboard_event",
        "freerdp_input_send_mouse_event",
        "WaitForMultipleObjects",
        "CreateEventA",
        "SetEvent",
        "ResetEvent",
        "CloseHandle",
        "WLog_GetRoot",
        "WLog_SetLogLevel",
        "PubSub_Subscribe",
        "WSAStartup",
    ];
    let types = [
        "rdpClientContext",
        "RDP_CLIENT_ENTRY_POINTS",
        "RDP_CLIENT_ENTRY_POINTS_V1",
        "freerdp",
        "rdpContext",
        "rdpGdi",
        "gdiBitmap",
        "GDI_DC",
        "GDI_WND",
        "GDI_RGN",
        "rdpUpdate",
        "rdpGraphics",
        "rdpPointer",
        "gdiPalette",
        "DispClientContext",
        "WSADATA",
        "DISPLAY_CONTROL_MONITOR_LAYOUT",
        "ChannelConnectedEventArgs",
        "ChannelDisconnectedEventArgs",
        "RdpgfxClientContext",
        "CliprdrClientContext",
        "CLIPRDR_HEADER",
        "CLIPRDR_CAPABILITIES",
        "CLIPRDR_CAPABILITY_SET",
        "CLIPRDR_GENERAL_CAPABILITY_SET",
        "CLIPRDR_MONITOR_READY",
        "CLIPRDR_FORMAT",
        "CLIPRDR_FORMAT_LIST",
        "CLIPRDR_FORMAT_LIST_RESPONSE",
        "CLIPRDR_FORMAT_DATA_REQUEST",
        "CLIPRDR_FORMAT_DATA_RESPONSE",
    ];
    let vars = [
        "FreeRDP_.*",
        "PTR_FLAGS_.*",
        "KBD_FLAGS_.*",
        "VERIFY_CERT_FLAG_.*",
        "RM_VERIFY_CERT_FLAG_.*",
        "RM_WAIT_FAILED",
        "WLOG_.*",
        "RDP_CLIENT_INTERFACE_VERSION",
        "MAXIMUM_WAIT_OBJECTS",
        "WAIT_FAILED",
        "WAIT_TIMEOUT",
        "DISP_DVC_CHANNEL_NAME",
        "DISPLAY_CONTROL_MONITOR_PRIMARY",
        "CHANNEL_RC_OK",
        "RDPGFX_DVC_CHANNEL_NAME",
        "CLIPRDR_SVC_CHANNEL_NAME",
        "CLIPRDR_FLAG_.*",
        "THREADING_FLAGS_DISABLE_THREADS",
        "TSC_PROXY_MODE_DIRECT",
        "CB_RESPONSE_OK",
        "CB_RESPONSE_FAIL",
        "CB_CAPSTYPE_GENERAL",
        "CB_CAPSTYPE_GENERAL_LEN",
        "CB_CAPS_VERSION_2",
        "CB_USE_LONG_FORMAT_NAMES",
    ];

    let mut builder = bindgen::Builder::default()
        .header("wrapper.h")
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        .derive_default(true)
        .generate_comments(false)
        .layout_tests(true);
    for path in &include_paths {
        builder = builder.clang_arg(format!("-I{}", path.display()));
    }
    for f in functions {
        builder = builder.allowlist_function(f);
    }
    for t in types {
        builder = builder.allowlist_type(t);
    }
    for v in vars {
        builder = builder.allowlist_var(v);
    }
    let bindings = builder.generate().expect("failed to generate FreeRDP bindings");
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR is set by cargo"));
    bindings
        .write_to_file(out.join("bindings.rs"))
        .expect("failed to write FreeRDP bindings");
}
