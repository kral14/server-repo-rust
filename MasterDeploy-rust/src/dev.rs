use axum::{http::{header, StatusCode}, response::{Html, IntoResponse, Response}, routing::get, Router};

use crate::AppState;

pub fn enabled() -> bool {
    std::env::var_os("MASTERDEPLOY_DEV_REVISION").is_some()
}

pub(crate) fn routes(router: Router<AppState>) -> Router<AppState> {
    if enabled() {
        router.route("/__dev/revision", get(revision))
    } else {
        router
    }
}

async fn revision() -> Response {
    let file = std::env::var_os("MASTERDEPLOY_DEV_REVISION").unwrap();
    match tokio::fs::read_to_string(file).await {
        Ok(value) => ([(header::CACHE_CONTROL, "no-store")], value).into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

pub(crate) fn document(name: &str) -> Response {
    let Ok(html) = std::fs::read_to_string(format!("templates/{name}.html")) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let script = r#"<script>
        let devRevision;
        setInterval(async () => {
            try {
                const response = await fetch('/__dev/revision', {cache: 'no-store'});
                if (!response.ok) return;
                const next = await response.text();
                if (devRevision !== undefined && next !== devRevision) location.reload();
                devRevision = next;
            } catch (_) {}
        }, 750);
    </script>"#;
    Html(html.replacen("</body>", &format!("{script}</body>"), 1)).into_response()
}
