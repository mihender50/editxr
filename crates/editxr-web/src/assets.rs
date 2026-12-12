//! Embedded static client assets for `editxr-web` (`F-060-UBI-02`, `F-060-UBI-33`).
//!
//! All bytes are embedded in the binary at compile time; no filesystem reads or
//! external network fetches ever occur at runtime.

/// Placeholder token inside `index.html` replaced per response with a fresh 128-bit CSP nonce.
pub const CSP_NONCE_PLACEHOLDER: &str = "__CSP_NONCE__";

/// Embedded HTML shell template (`/`).
pub const INDEX_HTML_TEMPLATE: &str = include_str!("../assets/index.html");

/// Embedded client JavaScript bundle (`/app.js`).
pub const APP_JS_BYTES: &[u8] = include_bytes!("../assets/app.js");

/// Embedded client stylesheet (`/app.css`).
pub const APP_CSS_BYTES: &[u8] = include_bytes!("../assets/app.css");

/// Renders `index.html` with `nonce` injected into `<meta name="csp-nonce" content="...">`.
pub fn render_index_html(nonce: &str) -> String {
    INDEX_HTML_TEMPLATE.replace(CSP_NONCE_PLACEHOLDER, nonce)
}
