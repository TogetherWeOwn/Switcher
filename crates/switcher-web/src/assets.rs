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

// A closed route table. Request paths never reach the filesystem.
pub(crate) fn get(path: &str) -> Option<(&'static str, &'static str)> {
    Some(match path {
        "/" => (HTML, DASHBOARD.as_str()),
        "/compact" => (HTML, include_str!("../assets/compact.html")),
        "/login" => (HTML, LOGIN.as_str()),
        "/assets/themes.css" => (CSS, include_str!("../assets/themes.css")),
        "/assets/app.css" => (CSS, include_str!("../assets/app.css")),
        "/assets/app.js" => (JS, include_str!("../assets/app.js")),
        "/assets/compact.js" => (JS, include_str!("../assets/compact.js")),
        _ => return None,
    })
}
