//! Runs in its own process (one integration test binary), before anything
//! else opens a socket. On Windows, FreeRDP resolves host names with
//! Winsock, which must be initialized by the client (`WSAStartup`); without
//! it every connection fails with `ERRCONNECT_DNS_NAME_NOT_FOUND`, even for
//! an IP address.

use rdp_ffi::{
    CertificateInfo, ChannelOptions, ClientCallbacks, ClientConfig, CursorUpdate, FrameUpdate, RdpClient,
    SecurityMode,
};

struct NoopCallbacks;

impl ClientCallbacks for NoopCallbacks {
    fn verify_certificate(&mut self, _info: CertificateInfo) -> bool {
        false
    }
    fn on_resize(&mut self, _width: u32, _height: u32) {}
    fn on_frame(&mut self, _update: FrameUpdate<'_>) {}
    fn on_cursor(&mut self, _cursor: CursorUpdate<'_>) {}
}

#[test]
fn ip_address_is_resolved_without_prior_socket_use() {
    let dir = std::env::temp_dir();
    let dir = dir.to_string_lossy();
    // Port 1 on the loopback address: nothing listens, so the connection
    // is refused after the address was resolved.
    let config = ClientConfig {
        host: "127.0.0.1",
        port: 1,
        username: "user",
        password: "pw",
        domain: "",
        width: 800,
        height: 600,
        security: SecurityMode::Negotiate,
        tcp_timeout_ms: 2000,
        config_dir: &dir,
        options: ChannelOptions::default(),
        gateway: None,
    };
    let mut client = RdpClient::new(&config, Box::new(NoopCallbacks)).expect("client");
    let err = client.connect().expect_err("nothing listens on port 1");
    assert!(
        !err.name.contains("DNS_NAME_NOT_FOUND"),
        "an IP address must not fail name resolution: {}",
        err.name
    );
}
