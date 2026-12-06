//! Responses the edge generates itself: error pages and request identifiers
//! (design specification sections 4.12 and 4.19).
//!
//! Every generated response has a status and a reason from Appendix C.3,
//! carries the request identifier, and comes as HTML, an RFC 9457 problem
//! document or plain text according to what the client accepts. In
//! development mode an application error's traceback is included.
//!
//! Custom pages replace the built-in ones by status or status and reason
//! at any of four levels, most specific first: the route, the release,
//! the host and the node. A page is a file read when the snapshot is
//! compiled, a MiniJinja template compiled then and rendered here for
//! each error (ADR 0100), or an application path the edge asks for the
//! page as a sub-request, which [`crate::serve`] runs when it finds a
//! [`Handler`] on the response.

use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::convert::Infallible;
use std::hash::{BuildHasher, Hasher};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use http::header::{
    ACCEPT, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, HeaderName, HeaderValue, RETRY_AFTER,
};
use http::{HeaderMap, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use muru_common::pages;
use muru_proto::edge::v1 as pb;

use crate::ResponseBody;
use crate::occasions::{self, Mode, Occasion};

/// The reason of a response the override replaced (section 4.12).
pub const OVERRIDE_REASON: &str = "error_override";

/// The response header an application sets to keep its own error
/// response when the override would replace it.
pub static X_MURU_ERROR_OVERRIDE: HeaderName = HeaderName::from_static("x-muru-error-override");

/// The largest page file read into memory.
const MAX_PAGE_BYTES: u64 = 1024 * 1024;

/// The response header carrying the request identifier.
pub static X_REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");

/// What a generated error response says.
pub struct Problem {
    /// The HTTP status.
    pub status: StatusCode,
    /// The reason from Appendix C.3, for example no_workers.
    pub reason: &'static str,
    /// One sentence for a person.
    pub description: String,
    /// A traceback or similar, shown only in development mode.
    pub detail: Option<String>,
    /// Seconds the client should wait before retrying, if any.
    pub retry_after: Option<u32>,
    /// Headers kept from the response the page replaces (section 4.12):
    /// Retry-After, WWW-Authenticate and Allow.
    pub headers: Vec<(HeaderName, HeaderValue)>,
    /// Addresses the built-in page lists under the description, each
    /// with what it is the address of (section 4.3).
    pub links: Box<[(String, String)]>,
}

impl Problem {
    /// A problem with just a status, reason and description.
    pub fn new(status: StatusCode, reason: &'static str, description: impl Into<String>) -> Self {
        Self {
            status,
            reason,
            description: description.into(),
            detail: None,
            retry_after: None,
            headers: Vec::new(),
            links: Box::default(),
        }
    }
}

/// What a custom page is (section 4.12).
#[derive(Debug)]
pub enum PageKind {
    /// A file's contents, read when the snapshot was compiled.
    File(Bytes),
    /// A template, compiled when the snapshot was and rendered for each
    /// error with the values of [`pages::Values`].
    Template(pages::Template),
    /// An application path asked for the page as a sub-request.
    Path(String),
}

/// A custom page for a status, or a status and reason.
#[derive(Debug)]
pub struct Page {
    /// The page.
    pub kind: PageKind,
    /// The content type a file or template is sent with.
    pub content_type: HeaderValue,
    /// Whose page it is and its key, for the log: `host shop: error page
    /// 503:maintenance`.
    name: String,
    /// Whether a failure to render the template has been logged, which
    /// is done once for a page and not once a request.
    failed: AtomicBool,
}

impl Page {
    /// The template rendered for one error, or none when rendering
    /// fails, which is logged the first time: the built-in page is sent
    /// in its place.
    fn render(&self, template: &pages::Template, values: &pages::Values<'_>) -> Option<String> {
        match template.render(values) {
            Ok(body) => Some(body),
            Err(error) => {
                if !self.failed.swap(true, Ordering::Relaxed) {
                    tracing::warn!(
                        page = %self.name,
                        %error,
                        "an error page's template could not be rendered, so the built-in page is \
                         sent in its place; this is logged once for the page"
                    );
                }

                None
            }
        }
    }
}

/// When a listed status of an application's own response is replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    /// Always.
    All,
    /// Only when the response has no body.
    EmptyBody,
    /// Only when the response is not JSON.
    NotJson,
    /// Only when the client accepts HTML.
    HtmlOnly,
}

/// The `error_override` of one level (section 4.12).
#[derive(Debug, Clone)]
pub struct Override {
    statuses: Vec<u16>,
    when: When,
}

/// The pages and override of one level: the node, a host, a release or
/// a route.
#[derive(Debug, Default)]
pub struct ErrorPolicy {
    pages: HashMap<String, Arc<Page>>,
    override_: Option<Override>,
}

impl ErrorPolicy {
    /// Compile one level's pages and override from the snapshot, reading
    /// each page file and compiling each template now. A file that
    /// cannot be read and a template that does not compile are reported.
    /// `level` says whose pages they are, for the log.
    pub async fn load(
        level: &str,
        pages: &[pb::ErrorPage],
        override_: Option<&pb::ErrorOverride>,
    ) -> Result<Self, String> {
        let mut compiled = HashMap::new();

        for page in pages {
            let (kind, content_type) = if !page.file.is_empty() {
                let path = Path::new(&page.file);
                let size = tokio::fs::metadata(path)
                    .await
                    .map_err(|error| format!("error page {}: {}: {error}", page.key, page.file))?
                    .len();

                if size > MAX_PAGE_BYTES {
                    return Err(format!(
                        "error page {}: {} is larger than {MAX_PAGE_BYTES} bytes",
                        page.key, page.file
                    ));
                }

                let content = tokio::fs::read(path)
                    .await
                    .map_err(|error| format!("error page {}: {}: {error}", page.key, page.file))?;
                (
                    PageKind::File(Bytes::from(content)),
                    crate::static_files::content_type(path),
                )
            } else if !page.template.is_empty() {
                let content_type = if page.content_type.is_empty() {
                    HeaderValue::from_static(pages::DEFAULT_CONTENT_TYPE)
                } else {
                    HeaderValue::from_str(&page.content_type).map_err(|_| {
                        format!(
                            "error page {}: {:?} is not a content type",
                            page.key, page.content_type
                        )
                    })?
                };

                // What applied the configuration compiled the template
                // by this function, so it compiles here.

                let html = content_type.to_str().is_ok_and(pages::is_html);
                let template = pages::Template::compile(&page.template, html)
                    .map_err(|error| format!("error page {}: template: {error}", page.key))?;
                (PageKind::Template(template), content_type)
            } else if page.path.starts_with('/') {
                (
                    PageKind::Path(page.path.clone()),
                    HeaderValue::from_static("text/html; charset=utf-8"),
                )
            } else {
                return Err(format!(
                    "error page {}: a file, a template or a path is needed",
                    page.key
                ));
            };

            compiled.insert(
                page.key.clone(),
                Arc::new(Page {
                    kind,
                    content_type,
                    name: format!("{level}: error page {}", page.key),
                    failed: AtomicBool::new(false),
                }),
            );
        }

        let override_ = match override_ {
            Some(table) => Some(Override {
                statuses: table
                    .statuses
                    .iter()
                    .filter_map(|status| u16::try_from(*status).ok())
                    .collect(),
                when: match table.when.as_str() {
                    "" | "all" => When::All,
                    "empty_body" => When::EmptyBody,
                    "not_json" => When::NotJson,
                    "html_only" => When::HtmlOnly,
                    other => {
                        return Err(format!("error_override: {other:?} is not a known when"));
                    }
                },
            }),
            None => None,
        };

        Ok(Self {
            pages: compiled,
            override_,
        })
    }

    /// Whether the level says nothing.
    pub fn is_empty(&self) -> bool {
        self.pages.is_empty() && self.override_.is_none()
    }

    /// The page for a status and reason at this level: the status:reason
    /// entry, else the status's.
    fn page(&self, status: u16, reason: &str) -> Option<Arc<Page>> {
        self.pages
            .get(&format!("{status}:{reason}"))
            .or_else(|| self.pages.get(&status.to_string()))
            .cloned()
    }
}

/// The levels in force for a request, most specific first.
#[derive(Debug, Clone, Default)]
pub struct Chain(Vec<Arc<ErrorPolicy>>);

impl Chain {
    /// The levels, most specific first; empty ones are left out.
    pub fn new(levels: Vec<Arc<ErrorPolicy>>) -> Self {
        Self(
            levels
                .into_iter()
                .filter(|level| !level.is_empty())
                .collect(),
        )
    }

    /// The page for a status and reason: the most specific level that
    /// has one for the status decides.
    pub fn page(&self, status: u16, reason: &str) -> Option<Arc<Page>> {
        self.0.iter().find_map(|level| level.page(status, reason))
    }

    /// The page configured for exactly this status and reason, at any
    /// level; a page for the status alone does not count.
    pub fn reason_page(&self, status: u16, reason: &str) -> Option<Arc<Page>> {
        let key = format!("{status}:{reason}");
        self.0
            .iter()
            .find_map(|level| level.pages.get(&key).cloned())
    }

    /// Whether, and when, an application's response with this status is
    /// replaced: the most specific level with an override decides.
    pub fn override_for(&self, status: u16) -> Option<When> {
        let override_ = self.0.iter().find_map(|level| level.override_.as_ref())?;
        override_
            .statuses
            .contains(&status)
            .then_some(override_.when)
    }
}

/// An application path to ask for the page (section 4.12), left on a
/// generated response for [`crate::serve`] to act on: the response
/// itself is the built-in page, used if the handler fails.
#[derive(Debug, Clone)]
pub struct Handler {
    /// The application path.
    pub path: String,
    /// The status the page is for, which the handler's response takes.
    pub status: StatusCode,
    /// The reason, for `muru.error_reason`.
    pub reason: &'static str,
    /// Headers the final response keeps from the problem.
    pub headers: Vec<(HeaderName, HeaderValue)>,
}

/// What a page is rendered with, beyond the problem.
pub struct Rendering<'a> {
    /// The request identifier.
    pub request_id: &'a str,
    /// What the client accepts, and whether tracebacks are shown.
    pub negotiation: &'a Negotiation,
    /// The custom pages in force.
    pub errors: &'a Chain,
    /// What a template has of the request (ADR 0100).
    pub request: &'a Asked<'a>,
    /// What the run was told about the traceback page's seasonal themes.
    pub occasions: occasions::Setting,
}

/// What a template is given of the request it answers, kept as the
/// request has it: the texts a template sees are made from it only when
/// a template is rendered, so a request that fails nowhere pays nothing
/// for them.
#[derive(Debug, Default)]
pub struct Asked<'a> {
    /// The Host header as the client sent it.
    pub host: Option<HeaderValue>,
    /// The request's target.
    pub uri: http::Uri,
    /// The request's method.
    pub method: http::Method,
    /// http or https, as the application would see it.
    pub scheme: &'static str,
    /// The application the request was given to, empty before one was
    /// chosen.
    pub app: &'a str,
    /// Its release, empty likewise.
    pub release: &'a str,
}

impl<'a> Asked<'a> {
    /// What a request asked for, from its head.
    pub fn new(
        parts: &http::request::Parts,
        scheme: &'static str,
        app: &'a str,
        release: &'a str,
    ) -> Self {
        Self {
            host: parts.headers.get(http::header::HOST).cloned(),
            uri: parts.uri.clone(),
            method: parts.method.clone(),
            scheme,
            app,
            release,
        }
    }

    /// A page's template rendered for a problem of this request; none
    /// when rendering fails.
    fn render(
        &self,
        page: &Page,
        template: &pages::Template,
        problem: &Problem,
        title: &str,
        request_id: &str,
    ) -> Option<String> {
        // The host is the Host header, or the authority of the target,
        // as sent: with its port in the address and without it alone.

        let host = self
            .host
            .as_ref()
            .and_then(|value| value.to_str().ok())
            .or_else(|| self.uri.authority().map(http::uri::Authority::as_str))
            .unwrap_or("")
            .trim();
        let path = self.uri.path();
        let query = self.uri.query().unwrap_or("");
        let scheme = self.scheme;

        let url = if query.is_empty() {
            format!("{scheme}://{host}{path}")
        } else {
            format!("{scheme}://{host}{path}?{query}")
        };

        page.render(
            template,
            &pages::Values {
                status: problem.status.as_u16(),
                title,
                reason: problem.reason,
                description: &problem.description,
                request_id,
                retry_after: problem.retry_after,
                host: &crate::routing::host_only(host),
                path,
                method: self.method.as_str(),
                scheme,
                query,
                url: &url,
                app: Some(self.app).filter(|app| !app.is_empty()),
                release: Some(self.release).filter(|release| !release.is_empty()),
            },
        )
    }
}

/// What the response depends on from the request.
pub struct Negotiation {
    /// What the client accepts, from its Accept header.
    pub format: Format,
    /// Whether tracebacks are shown.
    pub development: bool,
}

impl Negotiation {
    /// Read the client's preference from its request headers.
    pub fn from_headers(headers: &HeaderMap, development: bool) -> Self {
        Self {
            format: Format::from_accept(headers.get(ACCEPT)),
            development,
        }
    }
}

/// The representation of an error page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// text/html, for browsers.
    Html,
    /// application/problem+json (RFC 9457), for API clients.
    Problem,
    /// text/plain, for everything else.
    Text,
}

impl Format {
    /// HTML when the client lists it, a problem document when it asks for
    /// JSON, plain text otherwise. Weights are not considered.
    fn from_accept(accept: Option<&HeaderValue>) -> Self {
        let Some(accept) = accept.and_then(|value| value.to_str().ok()) else {
            return Format::Text;
        };
        let mut wants_json = false;

        for item in accept.split(',') {
            let media = item.split(';').next().unwrap_or("").trim();

            if media.eq_ignore_ascii_case("text/html") {
                return Format::Html;
            }

            if media.eq_ignore_ascii_case("application/json")
                || media.eq_ignore_ascii_case("application/problem+json")
            {
                wants_json = true;
            }
        }

        if wants_json {
            Format::Problem
        } else {
            Format::Text
        }
    }
}

/// Build the response for a problem: the custom page for its status and
/// reason when there is one, else the built-in page in the client's
/// format. A page that is an application path leaves a [`Handler`] on
/// the built-in response.
pub fn respond(problem: &Problem, rendering: &Rendering<'_>) -> Response<ResponseBody> {
    let title = problem.status.canonical_reason().unwrap_or("Error");
    let negotiation = rendering.negotiation;
    let detail = problem
        .detail
        .as_deref()
        .filter(|_| negotiation.development);
    let theme = theme(detail, negotiation.format, rendering.occasions);
    let page = rendering
        .errors
        .page(problem.status.as_u16(), problem.reason);
    let mut handler = None;

    let built_in = || {
        built_in(
            problem,
            title,
            rendering.request_id,
            negotiation.format,
            detail,
            theme,
        )
    };

    let (content_type, body) = match page.as_deref() {
        Some(Page {
            kind: PageKind::File(content),
            content_type,
            ..
        }) => (content_type.clone(), content.clone()),
        Some(
            page @ Page {
                kind: PageKind::Template(template),
                content_type,
                ..
            },
        ) => {
            let rendered =
                rendering
                    .request
                    .render(page, template, problem, title, rendering.request_id);

            match rendered {
                Some(body) => (content_type.clone(), Bytes::from(body)),
                None => built_in(),
            }
        }
        Some(Page {
            kind: PageKind::Path(path),
            ..
        }) => {
            let mut headers = problem.headers.clone();

            if let Some(seconds) = problem.retry_after {
                headers.push((RETRY_AFTER, HeaderValue::from(seconds)));
            }

            handler = Some(Handler {
                path: path.clone(),
                status: problem.status,
                reason: problem.reason,
                headers,
            });
            built_in()
        }
        None => built_in(),
    };

    let length = body.len();
    let body = Full::new(body)
        .map_err(|never: Infallible| match never {})
        .boxed_unsync();
    let mut response = Response::new(body);
    *response.status_mut() = problem.status;
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, content_type);
    headers.insert(CONTENT_LENGTH, HeaderValue::from(length));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));

    if let Some(seconds) = problem.retry_after {
        headers.insert(RETRY_AFTER, HeaderValue::from(seconds));
    }

    for (name, value) in &problem.headers {
        headers.insert(name.clone(), value.clone());
    }

    if let Some(handler) = handler {
        response.extensions_mut().insert(handler);
    }

    response
}

/// The seasonal theme for a built-in page: only the HTML page, and only
/// when it carries a traceback, so API clients and the pages of
/// production runs never see one.
fn theme(
    detail: Option<&str>,
    format: Format,
    occasions: occasions::Setting,
) -> Option<&'static Occasion> {
    detail
        .filter(|_| format == Format::Html)
        .and_then(|_| occasions.theme())
}

/// The built-in page in the client's format.
fn built_in(
    problem: &Problem,
    title: &str,
    request_id: &str,
    format: Format,
    detail: Option<&str>,
    theme: Option<&Occasion>,
) -> (HeaderValue, Bytes) {
    let (content_type, body) = match format {
        Format::Html => (
            "text/html; charset=utf-8",
            html(problem, title, request_id, detail, theme),
        ),
        Format::Problem => (
            "application/problem+json",
            json(problem, title, request_id, detail),
        ),
        Format::Text => (
            "text/plain; charset=utf-8",
            text(problem, title, request_id, detail),
        ),
    };

    (HeaderValue::from_static(content_type), Bytes::from(body))
}

fn text(problem: &Problem, title: &str, request_id: &str, detail: Option<&str>) -> String {
    let mut body = format!(
        "{} {}\nreason: {}\nrequest id: {}\n\n{}\n",
        problem.status.as_u16(),
        title,
        problem.reason,
        request_id,
        problem.description
    );

    for (name, url) in &problem.links {
        body.push_str(&format!("{name}: {url}\n"));
    }

    if let Some(detail) = detail {
        body.push('\n');
        body.push_str(detail);

        if !detail.ends_with('\n') {
            body.push('\n');
        }
    }

    body
}

fn json(problem: &Problem, title: &str, request_id: &str, detail: Option<&str>) -> String {
    let mut body = format!(
        "{{\"type\":\"about:blank\",\"title\":{},\"status\":{},\"detail\":{},\"reason\":{},\"request_id\":{}",
        json_string(title),
        problem.status.as_u16(),
        json_string(&problem.description),
        json_string(problem.reason),
        json_string(request_id)
    );

    if !problem.links.is_empty() {
        let links: Vec<String> = problem
            .links
            .iter()
            .map(|(name, url)| {
                format!(
                    "{{\"name\":{},\"url\":{}}}",
                    json_string(name),
                    json_string(url)
                )
            })
            .collect();
        body.push_str(&format!(",\"links\":[{}]", links.join(",")));
    }

    if let Some(detail) = detail {
        body.push_str(",\"traceback\":");
        body.push_str(&json_string(detail));
    }

    body.push_str("}\n");
    body
}

/// The built-in HTML page's stylesheet.
const PAGE_STYLES: &str = "\
body { margin: 0; padding: 3rem 1.5rem; font: 16px/1.5 system-ui, sans-serif; color: #1f2933; background: #f5f7fa; }\n\
main { max-width: 44rem; margin: 0 auto; }\n\
main.wide { max-width: none; }\n\
main.wide > :not(pre) { max-width: 44rem; margin-left: auto; margin-right: auto; }\n\
h1 { font-size: 1.75rem; margin: 0 0 1rem; }\n\
h1 span { color: #9aa5b1; font-weight: normal; margin-right: 0.5rem; }\n\
dl { display: grid; grid-template-columns: max-content 1fr; gap: 0.25rem 1rem; margin: 1.5rem 0; }\n\
dt { color: #616e7c; }\n\
pre { overflow: auto; padding: 1rem; background: #fff; border: 1px solid #d9e2ec; border-radius: 4px; font-size: 0.875rem; }\n\
footer { margin-top: 2rem; color: #9aa5b1; font-size: 0.875rem; }\n";

/// The built-in HTML page, with a seasonal theme when one is given: the
/// page is marked with the theme's name, its stylesheet is kept or
/// replaced as the theme says, and the theme's fragment follows the
/// content.
fn html(
    problem: &Problem,
    title: &str,
    request_id: &str,
    detail: Option<&str>,
    theme: Option<&Occasion>,
) -> String {
    let status = problem.status.as_u16();
    let marker = theme
        .map(|theme| format!(" data-occasion=\"{}\"", theme.id))
        .unwrap_or_default();

    let styles = if theme.is_some_and(|theme| theme.mode == Mode::Replace) {
        String::new()
    } else {
        format!("<style>\n{PAGE_STYLES}</style>\n")
    };

    // A page with a traceback lets the traceback take the window's width
    // (issue 650), the rest staying at its reading width.

    let main = if detail.is_some() {
        "<main class=\"wide\">"
    } else {
        "<main>"
    };

    let links = if problem.links.is_empty() {
        String::new()
    } else {
        let items: String = problem
            .links
            .iter()
            .map(|(name, url)| {
                format!(
                    "<li>{}: <a href=\"{}\">{}</a></li>\n",
                    escape(name),
                    escape(url),
                    escape(url)
                )
            })
            .collect();
        format!("<ul>\n{items}</ul>\n")
    };

    let mut body = format!(
        "<!doctype html>\n<html lang=\"en\"{marker}>\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>{status} {title}</title>\n{styles}</head>\n<body>\n{main}\n\
         <h1><span>{status}</span>{}</h1>\n<p>{}</p>\n{links}\
         <dl><dt>Reason</dt><dd>{}</dd><dt>Request id</dt><dd>{}</dd></dl>\n",
        escape(title),
        escape(&problem.description),
        escape(problem.reason),
        escape(request_id)
    );

    if let Some(detail) = detail {
        body.push_str("<pre>");
        body.push_str(&escape(detail));
        body.push_str("</pre>\n");
    }

    body.push_str("<footer>Muru</footer>\n</main>\n");

    if let Some(theme) = theme.filter(|theme| !theme.fragment.is_empty()) {
        body.push_str("<style>\n");
        body.push_str(occasions::BASE_STYLES);
        body.push_str("</style>\n");
        body.push_str(theme.fragment);
    }

    body.push_str("</body>\n</html>\n");
    body
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());

    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(character),
        }
    }

    out
}

fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');

    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            control if (control as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", control as u32));
            }
            other => out.push(other),
        }
    }

    out.push('"');
    out
}

/// Generates request identifiers: ULIDs, so they sort by time and never
/// repeat within a process, with the random part seeded once per process.
pub struct RequestIds {
    state: Mutex<IdState>,
}

struct IdState {
    last_millis: u64,
    random: u128,
}

const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

impl Default for RequestIds {
    fn default() -> Self {
        Self::new()
    }
}

impl RequestIds {
    /// Seed the random part from the process's own hash randomisation.
    pub fn new() -> Self {
        let mut random = 0u128;

        for _ in 0..2 {
            let mut hasher = RandomState::new().build_hasher();
            hasher.write_u64(std::process::id().into());
            random = (random << 64) | u128::from(hasher.finish());
        }

        Self {
            state: Mutex::new(IdState {
                last_millis: 0,
                random: random & ((1u128 << 80) - 1),
            }),
        }
    }

    /// The next identifier: 26 characters of Crockford base32.
    pub fn next(&self) -> String {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis() as u64)
            .unwrap_or(0)
            & ((1u64 << 48) - 1);
        let mut state = self.state.lock().expect("request id state poisoned");

        if millis > state.last_millis {
            state.last_millis = millis;
        } else {
            // Same millisecond, or the clock stepped back: stay monotonic.

            state.random = (state.random + 1) & ((1u128 << 80) - 1);
        }
        let value = (u128::from(state.last_millis) << 80) | state.random;
        let mut out = [b'0'; 26];

        for (index, slot) in out.iter_mut().enumerate() {
            let shift = 125 - 5 * index as u32;
            *slot = CROCKFORD[((value >> shift) & 31) as usize];
        }

        String::from_utf8(out.to_vec()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_ordered() {
        let ids = RequestIds::new();
        let first = ids.next();
        let second = ids.next();
        assert_eq!(first.len(), 26);
        assert!(second > first);
        assert!(first.bytes().all(|byte| CROCKFORD.contains(&byte)));
    }

    #[test]
    fn format_follows_accept() {
        let header = |value: &'static str| HeaderValue::from_static(value);
        assert_eq!(Format::from_accept(None), Format::Text);
        assert_eq!(Format::from_accept(Some(&header("*/*"))), Format::Text);
        assert_eq!(
            Format::from_accept(Some(&header("text/html,application/xhtml+xml,*/*;q=0.8"))),
            Format::Html
        );
        assert_eq!(
            Format::from_accept(Some(&header("application/json"))),
            Format::Problem
        );
        assert_eq!(
            Format::from_accept(Some(&header("application/problem+json, text/html"))),
            Format::Html
        );
    }

    #[test]
    fn a_theme_marks_the_html_traceback_page_and_nothing_else() {
        let forced = occasions::Setting::Forced("christmas");
        assert!(theme(Some("Traceback"), Format::Html, forced).is_some());
        assert!(theme(None, Format::Html, forced).is_none());
        assert!(theme(Some("Traceback"), Format::Problem, forced).is_none());
        assert!(theme(Some("Traceback"), Format::Text, forced).is_none());
        assert!(theme(Some("Traceback"), Format::Html, occasions::Setting::Off).is_none());

        let problem = Problem::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "app_error",
            "The application raised.",
        );
        let page = |id: &str| {
            html(
                &problem,
                "Internal Server Error",
                "01ARZ3NDEKTSV4RRFFQ69G5FAV",
                Some("Traceback <x>"),
                occasions::named(id),
            )
        };

        // An appended theme keeps the page's stylesheet and adds its own
        // with the fragment after the content; the traceback is escaped
        // as before.

        let christmas = page("christmas");
        assert!(
            christmas
                .starts_with("<!doctype html>\n<html lang=\"en\" data-occasion=\"christmas\">")
        );
        assert_eq!(christmas.matches("<style>").count(), 3);
        assert!(christmas.contains("<pre>Traceback &lt;x&gt;</pre>"));
        assert!(christmas.contains("<div class=\"occasion\" aria-hidden=\"true\">"));
        assert!(christmas.ends_with("</body>\n</html>\n"));

        // A replacing theme drops the page's stylesheet, and a replacing
        // theme with no fragment leaves the page bare.

        assert_eq!(page("caps-lock-day").matches("<style>").count(), 2);
        let naked = page("css-naked-day");
        assert!(!naked.contains("<style>"));
        assert!(naked.contains("data-occasion=\"css-naked-day\""));

        let plain = html(
            &problem,
            "Internal Server Error",
            "id",
            Some("Traceback"),
            None,
        );
        assert!(plain.starts_with("<!doctype html>\n<html lang=\"en\">"));
        assert_eq!(plain.matches("<style>").count(), 1);
        assert!(!plain.contains("occasion"));

        // Issue 650: a page with a traceback lets it take the window's
        // width, and one without keeps its column. A theme that replaces
        // the stylesheet and sets the column's width does the same.

        assert!(plain.contains("<main class=\"wide\">"), "{plain}");
        let bare = html(&problem, "Internal Server Error", "id", None, None);
        assert!(bare.contains("<main>\n"), "{bare}");

        for occasion in occasions::OCCASIONS {
            let page = page(occasion.id);

            if occasion.mode == Mode::Replace && page.contains("main { max-width") {
                assert!(page.contains("main.wide {"), "{}", occasion.id);
            }
        }
    }

    #[tokio::test]
    async fn the_most_specific_level_with_a_page_for_the_status_wins() {
        async fn level(pages: Vec<(&str, &str)>) -> Arc<ErrorPolicy> {
            let pages: Vec<pb::ErrorPage> = pages
                .into_iter()
                .map(|(key, template)| pb::ErrorPage {
                    key: key.to_owned(),
                    template: template.to_owned(),
                    ..Default::default()
                })
                .collect();
            Arc::new(ErrorPolicy::load("test", &pages, None).await.unwrap())
        }
        let route = level(vec![("500", "route")]).await;
        let host = level(vec![("404:no_route", "host"), ("404", "host-any")]).await;
        let node = level(vec![("404:internal_only", "node")]).await;
        let chain = Chain::new(vec![route, Arc::new(ErrorPolicy::default()), host, node]);
        let asked = Asked::default();
        let problem = Problem::new(StatusCode::NOT_FOUND, "no_route", "Nothing.");
        let text = |page: Option<Arc<Page>>| match page.as_deref() {
            Some(
                page @ Page {
                    kind: PageKind::Template(template),
                    ..
                },
            ) => asked
                .render(page, template, &problem, "Not Found", "id")
                .unwrap(),
            _ => String::new(),
        };
        assert_eq!(text(chain.page(500, "app_error")), "route");
        assert_eq!(text(chain.page(404, "no_route")), "host");
        assert_eq!(text(chain.page(404, "internal_only")), "host-any");
        assert_eq!(text(chain.page(503, "no_workers")), "");
    }

    #[tokio::test]
    async fn a_template_page_is_rendered_and_one_that_fails_gives_the_built_in_page() {
        let page = |key: &str, template: &str, content_type: &str| pb::ErrorPage {
            key: key.to_owned(),
            template: template.to_owned(),
            content_type: content_type.to_owned(),
            ..Default::default()
        };

        // The 503 page is accepted, its samples being short, and runs
        // out of fuel on a long path.

        let pages = [
            page(
                "404",
                "<p>{{ method }} {{ url }} {{ query }} on {{ host }}: {{ status }} {{ title }}, \
                 {{ reason }}, {{ description }} {{ request_id }} \
                 {% if app %}{{ app }}@{{ release }}{% else %}no app{% endif %}\
                 {% if retry_after %} retry {{ retry_after }}{% endif %}</p>",
                "",
            ),
            page("429", "{{ path }} in {{ retry_after }}s", "text/plain"),
            page(
                "503",
                "{% for a in path %}{% for b in path %}{% for c in path %}.{% endfor %}{% endfor %}{% endfor %}",
                "text/plain",
            ),
        ];
        let policy = Arc::new(ErrorPolicy::load("host shop", &pages, None).await.unwrap());
        let chain = Chain::new(vec![policy.clone()]);
        let negotiation = Negotiation {
            format: Format::Text,
            development: true,
        };

        let (mut parts, ()) = http::Request::post("/a'b?q=1&r=2")
            .header(http::header::HOST, "Shop.test:8443")
            .body(())
            .unwrap()
            .into_parts();
        let asked = Asked::new(&parts, "https", "", "");

        let body = |problem: &Problem, asked: &Asked| {
            let response = respond(
                problem,
                &Rendering {
                    request_id: "01ARZ3",
                    negotiation: &negotiation,
                    errors: &chain,
                    request: asked,
                    occasions: occasions::Setting::Off,
                },
            );
            let content_type = response.headers()[CONTENT_TYPE]
                .to_str()
                .unwrap()
                .to_owned();
            let body = futures::executor::block_on(response.into_body().collect())
                .unwrap()
                .to_bytes();
            (content_type, String::from_utf8(body.to_vec()).unwrap())
        };

        // Before an application is chosen, with no Retry-After, in HTML.

        let mut problem = Problem::new(StatusCode::NOT_FOUND, "no_route", "Nothing <here>.");
        problem.detail = Some("Traceback".to_owned());
        assert_eq!(
            body(&problem, &asked),
            (
                "text/html; charset=utf-8".to_owned(),
                "<p>POST https:&#x2f;&#x2f;Shop.test:8443&#x2f;a&#x27;b?q=1&amp;r=2 q=1&amp;r=2 \
                 on Shop.test: 404 Not Found, no_route, Nothing &lt;here&gt;. 01ARZ3 no app</p>"
                    .to_owned()
            )
        );

        // After one is, with a Retry-After, in a type that is not HTML.

        let asked = Asked::new(&parts, "https", "shop", "r1");
        let mut problem = Problem::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited", "Slow.");
        problem.retry_after = Some(7);
        assert_eq!(
            body(&problem, &asked),
            ("text/plain".to_owned(), "/a'b in 7s".to_owned())
        );

        // A render that fails gives the built-in page for the error, and
        // is noted once for the page.

        parts.uri = format!("/{}", "x".repeat(200)).parse().unwrap();
        let asked = Asked::new(&parts, "http", "shop", "r1");
        let problem = Problem::new(StatusCode::SERVICE_UNAVAILABLE, "no_workers", "None.");
        let failing = policy.page(503, "no_workers").unwrap();
        assert!(!failing.failed.load(Ordering::Relaxed));

        for _ in 0..2 {
            let (content_type, text) = body(&problem, &asked);
            assert_eq!(content_type, "text/plain; charset=utf-8");
            assert!(text.starts_with("503 Service Unavailable\nreason: no_workers"));
            assert!(failing.failed.load(Ordering::Relaxed));
        }

        // A template that does not compile is refused with its page.

        let refused = ErrorPolicy::load("test", &[page("500", "{{ nothing }}", "")], None)
            .await
            .unwrap_err();
        assert!(
            refused.starts_with("error page 500: template: line 1: nothing is not a value"),
            "{refused}"
        );
    }

    #[test]
    fn problem_document_is_json() {
        let problem = Problem::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "no_workers",
            "No \"worker\".",
        );
        let body = json(
            &problem,
            "Service Unavailable",
            "01ARZ3",
            Some("line1\nline2"),
        );
        assert!(body.starts_with("{\"type\":\"about:blank\",\"title\":\"Service Unavailable\""));
        assert!(body.contains("\"detail\":\"No \\\"worker\\\".\""));
        assert!(body.contains("\"traceback\":\"line1\\nline2\""));
    }
}
