//! A deterministic, in-memory website for benchmarking crawlers.
//!
//! cargo run --release --example bench_site -- [PORT] [PAGES]
//!
//! Serves `/` plus PAGES pages at `/p/{n}.html`. Each page links to ten other
//! pages, one stylesheet, one script and one of 200 images, and the stylesheet
//! references two background images.  Every page has distinct text, so
//! duplicate-page detection does not skip any of them.

use std::{fmt::Write, net::SocketAddr, sync::Arc};

use axum::{
    Router,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};

struct Site {
    pages: usize,
}

fn page(site: &Site, n: usize) -> String {
    let mut s = String::with_capacity(6000);
    let _ = write!(
        s,
        "<!DOCTYPE html><html><head><title>Page {n}</title>\
         <link rel=\"stylesheet\" href=\"/style.css\">\
         <script src=\"/js/app.js\"></script></head><body><h1>Page {n}</h1>\
         <img src=\"/img/{}.png\" alt=\"\"><ul>",
        n % 200
    );
    for k in 1..=10usize {
        let target = (n * 31 + k * 977 + k * k) % site.pages;
        let _ = write!(
            s,
            "<li><a href=\"/p/{target}.html\">Link to page {target}</a></li>"
        );
    }
    s.push_str("</ul>");
    for para in 0..8 {
        let _ = write!(
            s,
            "<p>Paragraph {para} of page {n}. Lorem ipsum dolor sit amet, consectetur \
             adipiscing elit, sed do eiusmod tempor incididunt ut labore et dolore magna \
             aliqua. Ut enim ad minim veniam, quis nostrud exercitation ullamco laboris \
             nisi ut aliquip ex ea commodo consequat. {}</p>",
            n * 7919 + para
        );
    }
    s.push_str("</body></html>\n");
    s
}

async fn index(State(site): State<Arc<Site>>) -> Response {
    let mut s = String::from("<!DOCTYPE html><html><head><title>Bench</title></head><body>");
    for n in 0..10.min(site.pages) {
        let _ = write!(s, "<a href=\"/p/{n}.html\">Page {n}</a> ");
    }
    s.push_str("</body></html>\n");
    html(s)
}

async fn page_handler(State(site): State<Arc<Site>>, Path(name): Path<String>) -> Response {
    match name
        .strip_suffix(".html")
        .and_then(|n| n.parse::<usize>().ok())
        .filter(|&n| n < site.pages)
    {
        Some(n) => html(page(&site, n)),
        None => (StatusCode::NOT_FOUND, "not found").into_response(),
    }
}

fn html(body: String) -> Response {
    ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], body).into_response()
}

async fn style() -> Response {
    (
        [(header::CONTENT_TYPE, "text/css")],
        "body { background: url(/img/bg.png); }\nh1 { background-image: url('/img/h1.png'); }\n",
    )
        .into_response()
}

async fn script() -> Response {
    (
        [(header::CONTENT_TYPE, "application/javascript")],
        "console.log('bench');\n",
    )
        .into_response()
}

async fn image(Path(name): Path<String>) -> Response {
    let seed = name
        .bytes()
        .fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
    let len = 1024 + (seed % 3072) as usize;
    let mut body = Vec::with_capacity(len);
    body.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut x = seed;
    while body.len() < len {
        x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
        body.push((x >> 16) as u8);
    }
    ([(header::CONTENT_TYPE, "image/png")], body).into_response()
}

#[tokio::main]
async fn main() {
    let mut args = std::env::args().skip(1);
    let port: u16 = args.next().and_then(|a| a.parse().ok()).unwrap_or(18500);
    let pages: usize = args.next().and_then(|a| a.parse().ok()).unwrap_or(5000);
    let site = Arc::new(Site { pages });
    let app = Router::new()
        .route("/", get(index))
        .route("/p/{name}", get(page_handler))
        .route("/style.css", get(style))
        .route("/js/app.js", get(script))
        .route("/img/{name}", get(image))
        .with_state(site);
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    println!("bench site with {pages} pages on http://{addr}/");
    axum::serve(listener, app).await.unwrap();
}
