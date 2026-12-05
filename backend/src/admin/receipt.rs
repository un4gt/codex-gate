use super::{SharedState, query_string};
use crate::{
    http::{self, HttpResponse},
    receipt::{Receipt, window},
    util,
};
use chrono::NaiveDate;
use hyper::{Request, StatusCode, body::Incoming};

pub(super) async fn handle(req: Request<Incoming>, state: SharedState) -> HttpResponse {
    let query = req.uri().query();
    let date = |key| query_string(query, key)?.parse::<NaiveDate>().ok();
    let now = util::now_ms();
    let zone = chrono_tz::Asia::Shanghai;
    let Some((from, to)) = date("from")
        .zip(date("to"))
        .filter(|(a, b)| window(*a, *b, zone, now).is_some())
    else {
        return http::json_error(
            StatusCode::BAD_REQUEST,
            "expected from <= to <= today (YYYY-MM-DD, Asia/Shanghai)",
        );
    };
    let receipt = match Receipt::build(&state, from, to, zone, now).await {
        Ok(r) => r,
        Err(e) => return http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    if query_string(query, "format").as_deref() == Some("preview") {
        let english = query_string(query, "lang").as_deref() == Some("en");
        return match tokio::task::spawn_blocking(move || {
            use base64::Engine;
            let pages = receipt
                .png_pages(english)?
                .into_iter()
                .map(|p| base64::engine::general_purpose::STANDARD.encode(p))
                .collect::<Vec<_>>();
            Ok::<_, String>(serde_json::json!({"receipt":receipt,"pages":pages}))
        })
        .await
        {
            Ok(Ok(preview)) => http::json(StatusCode::OK, &preview),
            Ok(Err(e)) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e),
            Err(e) => http::json_error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
    }
    http::json(StatusCode::OK, &receipt)
}
