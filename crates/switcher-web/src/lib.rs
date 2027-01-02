#![forbid(unsafe_code)]
use std::sync::LazyLock;

fn enrollment(page: &str) -> String {
    page.replace(
        "<!-- enrollment -->",
        include_str!("../assets/enrollment.html"),
    )
}

static DASHBOARD: LazyLock<String> =
    LazyLock::new(|| enrollment(include_str!("../assets/index.html")));
static LOGIN: LazyLock<String> = LazyLock::new(|| enrollment(include_str!("../assets/login.html")));

const HTML: &str = "text/html; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const JS: &str = "text/javascript; charset=utf-8";
const ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 48 48">
  <defs>
    <linearGradient id="bg" x1="0" y1="0" x2="0" y2="1">
      <stop offset="0" stop-color="#22332b"/>
      <stop offset="1" stop-color="#0a120e"/>
    </linearGradient>
    <linearGradient id="tr" gradientUnits="userSpaceOnUse" x1="30" y1="22" x2="62" y2="80">
      <stop offset="0" stop-color="#d4f76e"/>
      <stop offset=".5" stop-color="#43dc8d"/>
      <stop offset="1" stop-color="#10a89a"/>
    </linearGradient>
    <mask id="cut" maskUnits="userSpaceOnUse" x="0" y="0" width="100" height="100">
      <rect width="100" height="100" fill="#fff"/>
      <circle cx="68" cy="28" r="13.4" fill="#000"/>
    </mask>
  </defs>
  <rect width="48" height="48" rx="11" fill="url(#bg)"/>
  <rect x=".5" y=".5" width="47" height="47" rx="10.5" fill="none" stroke="#fff" stroke-opacity=".12"/>
  <g transform="translate(24 24) scale(.5) translate(-52.9 -47.1)">
    <path d="M68 28H44A11 11 0 0 0 44 50H56A11 11 0 0 1 56 72H32" fill="none"
      stroke="url(#tr)" stroke-width="10.5" stroke-linecap="round" stroke-linejoin="round" mask="url(#cut)"/>
    <circle cx="68" cy="28" r="11" fill="#f4fff8"/>
  </g>
</svg>"##;

/// Authoritative route-to-asset manifest shared by HTTP routing, tests, and static checks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AssetSpec {
    pub route: &'static str,
    pub asset_file: Option<&'static str>,
    pub mime: &'static str,
    pub is_html_page: bool,
}

pub const ASSETS: &[AssetSpec] = &[
    AssetSpec {
        route: "/",
        asset_file: Some("index.html"),
        mime: HTML,
        is_html_page: true,
    },
    AssetSpec {
        route: "/compact",
        asset_file: Some("compact.html"),
        mime: HTML,
        is_html_page: true,
    },
    AssetSpec {
        route: "/login",
        asset_file: Some("login.html"),
        mime: HTML,
        is_html_page: true,
    },
    AssetSpec {
        route: "/phone",
        asset_file: Some("phone.html"),
        mime: HTML,
        is_html_page: true,
    },
    AssetSpec {
        route: "/favicon.ico",
        asset_file: None,
        mime: "image/svg+xml",
        is_html_page: false,
    },
    AssetSpec {
        route: "/assets/themes.css",
        asset_file: Some("themes.css"),
        mime: CSS,
        is_html_page: false,
    },
    AssetSpec {
        route: "/assets/app.css",
        asset_file: Some("app.css"),
        mime: CSS,
        is_html_page: false,
    },
    AssetSpec {
        route: "/assets/app.js",
        asset_file: Some("app.js"),
        mime: JS,
        is_html_page: false,
    },
    AssetSpec {
        route: "/assets/ui.js",
        asset_file: Some("ui.js"),
        mime: JS,
        is_html_page: false,
    },
    AssetSpec {
        route: "/assets/compact.js",
        asset_file: Some("compact.js"),
        mime: JS,
        is_html_page: false,
    },
    AssetSpec {
        route: "/assets/phone.js",
        asset_file: Some("phone.js"),
        mime: JS,
        is_html_page: false,
    },
];

/// Embedded fragment files composed into HTML pages rather than served standalone.
pub const EMBEDDED_FRAGMENTS: &[&str] = &["enrollment.html"];

pub fn get(path: &str) -> Option<(&'static str, &'static str)> {
    Some(match path {
        "/" => (HTML, DASHBOARD.as_str()),
        "/compact" => (HTML, include_str!("../assets/compact.html")),
        "/login" => (HTML, LOGIN.as_str()),
        "/phone" => (HTML, include_str!("../assets/phone.html")),
        "/favicon.ico" => ("image/svg+xml", ICON),
        "/assets/themes.css" => (CSS, include_str!("../assets/themes.css")),
        "/assets/app.css" => (CSS, include_str!("../assets/app.css")),
        "/assets/app.js" => (JS, include_str!("../assets/app.js")),
        "/assets/ui.js" => (JS, include_str!("../assets/ui.js")),
        "/assets/compact.js" => (JS, include_str!("../assets/compact.js")),
        "/assets/phone.js" => (JS, include_str!("../assets/phone.js")),
        _ => return None,
    })
}
