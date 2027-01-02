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
const ICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32">
  <rect width="32" height="32" rx="9" fill="#6554cf"/>
  <path d="M7 11h18l-5-5M25 21H7l5 5" fill="none" stroke="white" stroke-width="2.5" stroke-linejoin="round"/>
</svg>"##;

// A closed route table. Request paths never reach the filesystem.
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
        "/assets/compact.js" => (JS, include_str!("../assets/compact.js")),
        "/assets/phone.js" => (JS, include_str!("../assets/phone.js")),
        _ => return None,
    })
}
