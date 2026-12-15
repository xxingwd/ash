use std::{
    net::IpAddr,
    rc::Rc,
    sync::{Arc, LazyLock},
    time::Duration,
};

use ash_core::{define_tool_with_options, CancellationToken, Tool, ToolError};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use htmd::{HtmlToMarkdown, Node};
use markup5ever_rcdom::NodeData;
use reqwest::{header, Client, Response, Url};
use schemars::JsonSchema;
use serde::Deserialize;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_TIMEOUT: Duration = Duration::from_mins(2);
const MAX_RESPONSE_BYTES: usize = 5 * 1024 * 1024;
const MAX_REDIRECTS: usize = 10;
const MAX_CLIENT_SIDE_REDIRECTS: usize = 2;
const ASH_USER_AGENT: &str = concat!("ash/", env!("CARGO_PKG_VERSION"));
const ACCEPT: &str =
    "text/markdown;q=1.0, text/x-markdown;q=0.9, text/plain;q=0.8, text/html;q=0.7, application/xhtml+xml;q=0.7, */*;q=0.1";

#[derive(Deserialize, JsonSchema)]
struct WebFetchArgs {
    /// HTTP or HTTPS URL to fetch
    url: String,
    /// Request timeout in seconds; defaults to 30 and cannot exceed 120
    timeout: Option<f64>,
}

pub fn tool() -> Result<Arc<dyn Tool>, ToolError> {
    define_tool_with_options(
        "webfetch",
        "Fetch an HTTP or HTTPS URL. Private and loopback targets are refused; configured proxies are trusted. HTML is converted to Markdown; recognized search pages omit navigation while preserving results, snippets, and reference links. Markdown and other textual responses are returned as text. Responses are limited to 5MB.",
        ash_core::ToolOptions { preview, ..Default::default() },
        move |ctx, args: WebFetchArgs| {
            let deadline = ctx.require_deadline();
            let cancellation = ctx.cancellation;
            async move {
                let deadline = deadline?;
                crate::path::ensure_running(&cancellation, deadline)?;
                let url = parse_url(&args.url)?;
                let client = client_builder(&url)
                    .build()
                    .map_err(|error| ToolError::Execution(format!("cannot build HTTP client: {error}")))?;
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                let timeout = parse_timeout(args.timeout, remaining)?;
                let request = async { fetch_public(&client, url, &cancellation).await };
                tokio::select! {
                    result = tokio::time::timeout(timeout, request) => {
                        result.map_err(|_| ToolError::Timeout(timeout))?
                    }
                    () = cancellation.cancelled() => Err(ToolError::Cancelled),
                }
            }
        },
    )
}

fn parse_url(input: &str) -> Result<Url, ToolError> {
    let url =
        Url::parse(input).map_err(|error| ToolError::Execution(format!("invalid URL: {error}")))?;
    if !is_http_url(&url) {
        return Err(ToolError::Execution(
            "URL must use http:// or https://".into(),
        ));
    }
    if has_url_credentials(&url) {
        return Err(ToolError::Execution(
            "URL must not include username or password".into(),
        ));
    }
    Ok(url)
}

fn is_http_url(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
}

fn parse_timeout(seconds: Option<f64>, framework_limit: Duration) -> Result<Duration, ToolError> {
    let requested = match seconds {
        Some(seconds) => crate::timeout::parse_positive_seconds(seconds)?,
        None => DEFAULT_TIMEOUT,
    };
    if requested > MAX_TIMEOUT {
        return Err(ToolError::Execution(format!(
            "timeout cannot exceed {} seconds",
            MAX_TIMEOUT.as_secs()
        )));
    }
    Ok(requested.min(framework_limit))
}

fn client_side_redirect_destination(html: &str, page_url: &Url) -> Option<Url> {
    let target = meta_refresh_target(html).or_else(|| script_redirect_target(html))?;
    page_url.join(&target).ok().filter(is_http_url)
}

fn meta_refresh_target(html: &str) -> Option<String> {
    static META_TAG: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?is)<meta\b[^>]*>").expect("meta tag pattern"));
    static ATTRIBUTE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r#"(?is)([a-z][a-z0-9:_-]*)\s*=\s*(?:\"([^\"]*)\"|'([^']*)'|([^\s\"'<>`]+))"#,
        )
        .expect("attribute pattern")
    });

    for tag in META_TAG.find_iter(html) {
        let mut http_equiv = None;
        let mut content = None;
        for captures in ATTRIBUTE.captures_iter(tag.as_str()) {
            let name = captures.get(1)?.as_str();
            let value = captures
                .get(2)
                .or_else(|| captures.get(3))
                .or_else(|| captures.get(4))
                .map(|value| value.as_str())?;
            match name.to_ascii_lowercase().as_str() {
                "http-equiv" => http_equiv = Some(value),
                "content" => content = Some(value),
                _ => {}
            }
        }
        if !http_equiv.is_some_and(|value| value.eq_ignore_ascii_case("refresh")) {
            continue;
        }
        let Some(content) = content else {
            continue;
        };
        let Some((_, target)) = content.split_once(';') else {
            continue;
        };
        let Some((name, value)) = target.split_once('=') else {
            continue;
        };
        if !name.trim().eq_ignore_ascii_case("url") {
            continue;
        }
        let target = value.trim().trim_matches(['\"', '\'']);
        if !target.is_empty() {
            return Some(target.to_string());
        }
    }
    None
}

fn script_redirect_target(html: &str) -> Option<String> {
    static SCRIPT: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?is)<script\b[^>]*>(.*?)</script\s*>").expect("script pattern")
    });
    static HREF: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r#"(?is)^\s*(?:window\s*\.\s*)?location\s*\.\s*href\s*=\s*[\"']([^\"']+)[\"']\s*;?\s*$"#,
        )
        .expect("location assignment pattern")
    });
    static CALL: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r#"(?is)^\s*(?:window\s*\.\s*)?location\s*\.\s*(?:replace|assign)\s*\(\s*[\"']([^\"']+)[\"']\s*\)\s*;?\s*$"#,
        )
        .expect("location call pattern")
    });

    for script_body in SCRIPT
        .captures_iter(html)
        .filter_map(|captures| captures.get(1))
    {
        if let Some(target) = HREF
            .captures(script_body.as_str())
            .and_then(|captures| captures.get(1))
            .or_else(|| {
                CALL.captures(script_body.as_str())
                    .and_then(|captures| captures.get(1))
            })
        {
            return Some(target.as_str().to_string());
        }
    }
    None
}

fn has_url_credentials(url: &Url) -> bool {
    !url.username().is_empty() || url.password().is_some()
}

fn validate_public_url(url: &Url) -> Result<(), ToolError> {
    let Some(host) = url.host_str() else {
        return Err(ToolError::Execution(
            "URL must include a public hostname".into(),
        ));
    };
    let host = host
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local") {
        return Err(private_address_error());
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_non_public_ip(ip) {
            return Err(private_address_error());
        }
    }
    Ok(())
}

fn is_non_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [first, second, third, fourth] = ip.octets();
            first == 0
                || ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_broadcast()
                || ip.is_multicast()
                || (first == 100 && (64..128).contains(&second))
                || (first == 198 && (18..20).contains(&second))
                || (first == 192 && second == 0 && third == 0)
                || (first == 192 && second == 0 && third == 2)
                || (first == 198 && second == 51 && third == 100)
                || (first == 203 && second == 0 && third == 113)
                || first >= 240
                || (first == 255 && second == 255 && third == 255 && fourth == 255)
        }
        IpAddr::V6(ip) => {
            if let Some(mapped) = ip.to_ipv4_mapped() {
                return is_non_public_ip(IpAddr::V4(mapped));
            }
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_unique_local()
                || ip.is_unicast_link_local()
                || ip.is_multicast()
                || ip.segments().starts_with(&[0x2001, 0x0db8])
        }
    }
}

fn client_builder(url: &Url) -> reqwest::ClientBuilder {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .dns_resolver(Arc::new(PublicResolver {
            target: url.host_str().unwrap_or_default().to_owned(),
        }))
}

struct PublicResolver {
    target: String,
}
impl reqwest::dns::Resolve for PublicResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_owned();
        // A configured proxy is trusted and may itself live on a private network.
        // With remote DNS, the proxy also owns destination address enforcement.
        let is_target = host.eq_ignore_ascii_case(&self.target);
        Box::pin(async move {
            let addresses = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|error| Box::new(error) as Box<dyn std::error::Error + Send + Sync>)?
                .filter(|address| !is_target || !is_non_public_ip(address.ip()))
                .collect::<Vec<_>>();
            if addresses.is_empty() {
                return Err(Box::new(std::io::Error::other(
                    "hostname resolves only to non-public addresses",
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            Ok(Box::new(addresses.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

fn private_address_error() -> ToolError {
    ToolError::Execution("URL must use a public address".into())
}

fn accepted_redirect(from: &Url, target: Url, require_public: bool) -> Result<Url, ToolError> {
    if !is_http_url(&target) {
        return Err(ToolError::Execution(format!(
            "redirect target uses an unsupported scheme: {target}"
        )));
    }
    if has_url_credentials(&target) {
        return Err(ToolError::Execution(
            "redirect target must not include username or password".into(),
        ));
    }
    if require_public {
        validate_public_url(&target)?;
    }
    if !same_origin(from, &target) {
        return Err(ToolError::Execution(format!(
            "page redirects to another origin: {target}; fetch the destination directly"
        )));
    }
    Ok(target)
}

fn consume_redirect(count: &mut usize, limit: usize, kind: &str) -> Result<(), ToolError> {
    if *count == limit {
        return Err(ToolError::Execution(format!(
            "too many {kind} redirects (limit {limit})"
        )));
    }
    *count += 1;
    Ok(())
}

fn same_origin(left: &Url, right: &Url) -> bool {
    left.scheme() == right.scheme()
        && left.host() == right.host()
        && left.port_or_known_default() == right.port_or_known_default()
}

async fn fetch_public(
    client: &Client,
    url: Url,
    cancellation: &CancellationToken,
) -> Result<ash_core::ToolOutput, ToolError> {
    let (text, url) = fetch_with(client, url, cancellation, true).await?;
    let receipt = Some(Box::new(ash_core::ToolResource::Url { url: url.into() }));
    Ok(ash_core::ToolOutput {
        receipt,
        ..text.into()
    })
}

fn preview(input: &serde_json::Value) -> ash_core::ToolPreview {
    let url = input["url"].as_str().unwrap_or_default();
    let mut preview = ash_core::ToolPreview::text(url);
    if url.starts_with("https://") || url.starts_with("http://") {
        preview.resource = Some(ash_core::ToolResource::Url { url: url.into() });
    }
    preview
}

#[cfg(test)]
async fn fetch(
    client: &Client,
    url: Url,
    cancellation: &CancellationToken,
) -> Result<String, ToolError> {
    fetch_with(client, url, cancellation, false)
        .await
        .map(|(text, _)| text)
}

async fn fetch_with(
    client: &Client,
    url: Url,
    cancellation: &CancellationToken,
    require_public: bool,
) -> Result<(String, Url), ToolError> {
    if require_public {
        validate_public_url(&url)?;
    }
    let mut current_url = url;
    let mut redirect_count = 0;
    let mut client_side_redirect_count = 0;

    loop {
        let response = send(client, current_url.clone()).await?;
        let status = response.status();

        if status.is_redirection() {
            let page_url = response.url().clone();
            let Some(location) = response.headers().get(header::LOCATION) else {
                return Err(ToolError::Execution(format!(
                    "HTTP redirect {status} is missing a Location header"
                )));
            };
            let location = location.to_str().map_err(|_| {
                ToolError::Execution(format!(
                    "HTTP redirect {status} has an invalid Location header"
                ))
            })?;
            let target = page_url.join(location).map_err(|error| {
                ToolError::Execution(format!("invalid redirect target: {error}"))
            })?;
            let target = accepted_redirect(&page_url, target, require_public)?;
            consume_redirect(&mut redirect_count, MAX_REDIRECTS, "HTTP")?;
            current_url = target;
            continue;
        }

        if !status.is_success() {
            return Err(ToolError::Execution(format!("HTTP {status}")));
        }
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if !is_textual_content_type(&content_type) {
            return Err(ToolError::Execution(format!(
                "unsupported response content type: {content_type}"
            )));
        }

        let page_url = response.url().clone();
        let body = collect_body(response, cancellation).await?;
        let text = String::from_utf8_lossy(&body).into_owned();
        let html = is_html(&content_type, &text);
        if html {
            if let Some(target) = client_side_redirect_destination(&text, &page_url) {
                if target != page_url {
                    let target = accepted_redirect(&page_url, target, require_public)?;
                    consume_redirect(
                        &mut client_side_redirect_count,
                        MAX_CLIENT_SIDE_REDIRECTS,
                        "client-side",
                    )?;
                    current_url = target;
                    continue;
                }
            }
        }

        let content = if html {
            html_to_markdown(text, page_url.clone(), cancellation).await?
        } else {
            text
        };
        if html && lacks_meaningful_text(&content) {
            return Err(ToolError::Execution(
                "response contains no meaningful text; the page may require JavaScript to render"
                    .into(),
            ));
        }
        return Ok((format_success(status, content), page_url));
    }
}

async fn send(client: &Client, url: Url) -> Result<Response, ToolError> {
    client
        .get(url)
        .header(header::USER_AGENT, ASH_USER_AGENT)
        .header(header::ACCEPT, ACCEPT)
        .header(header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
        .send()
        .await
        .map_err(|error| ToolError::Execution(format!("request failed: {}", error.without_url())))
}

async fn collect_body(
    mut response: Response,
    cancellation: &CancellationToken,
) -> Result<Vec<u8>, ToolError> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
    {
        return Err(response_too_large());
    }

    let capacity = response
        .content_length()
        .and_then(|length| usize::try_from(length).ok())
        .unwrap_or(64 * 1024)
        .min(MAX_RESPONSE_BYTES);
    let mut body = Vec::with_capacity(capacity);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| ToolError::Execution(format!("cannot read response: {error}")))?
    {
        if cancellation.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            return Err(response_too_large());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn response_too_large() -> ToolError {
    ToolError::Execution(format!(
        "response exceeds the {}MB limit",
        MAX_RESPONSE_BYTES / (1024 * 1024)
    ))
}

fn is_textual_content_type(content_type: &str) -> bool {
    content_type.is_empty()
        || content_type.starts_with("text/")
        || content_type == "application/json"
        || content_type.ends_with("+json")
        || content_type == "application/xml"
        || content_type.ends_with("+xml")
        || matches!(
            content_type,
            "application/javascript" | "application/x-javascript"
        )
}

fn is_html(content_type: &str, text: &str) -> bool {
    if matches!(content_type, "text/html" | "application/xhtml+xml") {
        return true;
    }
    if !content_type.is_empty() {
        return false;
    }
    let prefix = text
        .trim_start()
        .chars()
        .take(32)
        .collect::<String>()
        .to_ascii_lowercase();
    prefix.starts_with("<!doctype html") || prefix.starts_with("<html")
}

async fn html_to_markdown(
    html: String,
    page_url: Url,
    cancellation: &CancellationToken,
) -> Result<String, ToolError> {
    if cancellation.is_cancelled() {
        return Err(ToolError::Cancelled);
    }
    tokio::task::spawn_blocking(move || convert_html(&html, &page_url))
        .await
        .map_err(|error| ToolError::Execution(format!("HTML conversion task failed: {error}")))?
        .map_err(|error| ToolError::Execution(format!("cannot convert HTML to Markdown: {error}")))
}

fn convert_html(html: &str, page_url: &Url) -> Result<String, std::io::Error> {
    let tree = HtmlToMarkdown::new().html_to_tree(html)?;
    let search_classes = search_result_classes(page_url);
    let results = search_classes
        .map(|classes| find_search_results(&tree, classes))
        .unwrap_or_default();
    let base_url = base_href(&tree)
        .and_then(|href| page_url.join(&href).ok())
        .filter(is_http_url)
        .unwrap_or_else(|| page_url.clone());
    let mut skip_tags = vec![
        "script", "style", "meta", "link", "noscript", "iframe", "object", "embed", "template",
        "canvas", "svg", "nav",
    ];
    if !results.is_empty() {
        skip_tags.extend(["footer", "search", "img"]);
    }
    let converter = HtmlToMarkdown::builder().skip_tags(skip_tags).build();
    // Preserve content in unfamiliar result layouts and featured answers even
    // when other results match our heuristics. Only recognized titles receive
    // search-specific destination hints.
    normalize_links(&tree, &base_url, LinkContext::Document);
    for node in results {
        normalize_links(&node, &base_url, LinkContext::SearchResult);
    }
    if search_classes.is_none() {
        prune_non_content(&tree);
        if let Some(content) = main_content(&tree) {
            return Ok(compact_markdown(&converter.tree_to_markdown(&content)));
        }
    }
    Ok(compact_markdown(&converter.tree_to_markdown(&tree)))
}

fn compact_markdown(markdown: &str) -> String {
    let mut output = String::new();
    let mut open_fence = None;
    let mut previous_blank = false;
    for line in markdown.lines() {
        if let Some(open_len) = open_fence {
            if let Some(close_len) = closing_backtick_fence(line, open_len) {
                output.push_str(&"`".repeat(close_len));
                output.push('\n');
                open_fence = None;
                previous_blank = false;
                continue;
            }
            output.push_str(line);
            output.push('\n');
            continue;
        }
        let trimmed = line.trim_start();
        if let Some((len, fence)) = opening_backtick_fence(trimmed) {
            output.push_str(&fence);
            output.push('\n');
            open_fence = Some(len);
            previous_blank = false;
            continue;
        }
        let cleaned = clean_markdown_line(line);
        if cleaned.trim().is_empty() || is_empty_table_padding(&cleaned) {
            if !previous_blank && !output.is_empty() {
                output.push('\n');
            }
            previous_blank = true;
            continue;
        }
        output.push_str(cleaned.trim_end());
        output.push('\n');
        previous_blank = false;
    }
    output.trim().to_string()
}

fn backtick_run(text: &str) -> usize {
    text.bytes().take_while(|byte| *byte == b'`').count()
}

fn opening_backtick_fence(trimmed: &str) -> Option<(usize, String)> {
    let len = backtick_run(trimmed);
    if len < 3 {
        return None;
    }
    let mut fence = "`".repeat(len);
    fence.push_str(fence_language(&trimmed[len..]));
    Some((len, fence))
}

fn fence_language(info: &str) -> &str {
    info.split_whitespace()
        .next()
        .filter(|lang| {
            lang.len() <= 24
                && lang
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '#'))
        })
        .unwrap_or("")
}

fn closing_backtick_fence(line: &str, open_len: usize) -> Option<usize> {
    let indent = line.bytes().take_while(|byte| *byte == b' ').count();
    if indent > 3 {
        return None;
    }
    let rest = &line[indent..];
    let len = backtick_run(rest);
    (len >= open_len && rest[len..].trim_end().is_empty()).then_some(len)
}

fn clean_markdown_line(line: &str) -> String {
    static NOISE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r#"(?i)\\\[\[edit\]\([^)]+\)\]|!\[[^\]]*\]\([^)]*(?:camo\.githubusercontent\.com|data:)[^)]*\)|!\[[^\]]*\]\([^)]{160,}\)|\[[^\]]*\]\([^)]*(?:action=edit|的直接链接)[^)]*\)|\[\]\([^)]*\)"#,
        )
        .expect("noise pattern")
    });
    static LONG_SPACE: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"[ \t\u{200b}]{8,}").expect("space pattern"));
    static LONG_DASH: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"-{12,}").expect("dash pattern"));

    let decoded = line
        .replace("&nbsp;", " ")
        .replace("&#32;", " ")
        .replace("&#x20;", " ")
        .replace("&#X20;", " ");
    let stripped = NOISE.replace_all(&decoded, "");
    LONG_DASH
        .replace_all(&LONG_SPACE.replace_all(&stripped, " "), "---")
        .into_owned()
}

fn is_empty_table_padding(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.contains('|')
        && trimmed
            .chars()
            .all(|ch| matches!(ch, '|' | '-' | ':' | ' '))
        && !trimmed.contains("---")
}

const MIN_CONTENT_TEXT: usize = 20;

fn main_content(root: &Rc<Node>) -> Option<Rc<Node>> {
    let mut best = None;
    let mut ambiguous = false;
    find_best_content(root, &mut best, &mut ambiguous);
    // Multiple equal candidates can be cards or sibling articles. Keep the page
    // rather than silently discarding all but the first one.
    if ambiguous {
        return None;
    }
    best.map(|(_, node)| node)
}

fn find_best_content(node: &Rc<Node>, best: &mut Option<(usize, Rc<Node>)>, ambiguous: &mut bool) {
    if let Some(rank) = content_rank(node) {
        if text_len(node) >= MIN_CONTENT_TEXT {
            match best.as_ref() {
                Some((best_rank, _)) if rank == *best_rank => *ambiguous = true,
                Some((best_rank, _)) if rank > *best_rank => {}
                _ => {
                    *best = Some((rank, Rc::clone(node)));
                    *ambiguous = false;
                }
            }
        }
    }
    for child in node.children.borrow().iter() {
        find_best_content(child, best, ambiguous);
    }
}

const CONTENT_SELECTORS: [&str; 6] = [
    "mw-content-text",
    "readme",
    "markdown-body",
    "theme-doc-markdown",
    "main",
    "article",
];

fn content_rank(node: &Node) -> Option<usize> {
    let NodeData::Element { name, .. } = &node.data else {
        return None;
    };
    let tag = name.local.as_ref();
    let id = element_attr(node, "id");
    let class = element_attr(node, "class");
    let role = element_attr(node, "role");
    CONTENT_SELECTORS.iter().position(|selector| {
        id.as_deref() == Some(*selector)
            || class
                .as_deref()
                .is_some_and(|class| class.split_ascii_whitespace().any(|item| item == *selector))
            || tag == *selector
            || (*selector == "main" && role.as_deref() == Some("main"))
    })
}

fn prune_non_content(node: &Rc<Node>) {
    let kept = {
        let mut children = node.children.borrow_mut();
        children.retain(|child| !is_noise(child));
        children.iter().cloned().collect::<Vec<_>>()
    };
    for child in kept {
        prune_non_content(&child);
    }
}

fn is_noise(node: &Node) -> bool {
    let NodeData::Element { name, .. } = &node.data else {
        return false;
    };
    let tag = name.local.as_ref();
    if has_hidden_attribute(node) {
        return true;
    }
    if element_attr(node, "aria-hidden").is_some_and(|value| value.eq_ignore_ascii_case("true")) {
        return true;
    }
    if element_attr(node, "style").is_some_and(|style| style_hides_element(&style)) {
        return true;
    }
    tag == "img"
        && element_attr(node, "src").is_some_and(|src| src.starts_with("data:") || src.len() > 512)
}

fn style_hides_element(style: &str) -> bool {
    style.split(';').any(|declaration| {
        let Some((property, value)) = declaration.split_once(':') else {
            return false;
        };
        let property = property.trim();
        let value = value.trim().trim_end_matches("!important").trim();
        (property.eq_ignore_ascii_case("display") && value.eq_ignore_ascii_case("none"))
            || (property.eq_ignore_ascii_case("visibility")
                && matches!(value.to_ascii_lowercase().as_str(), "hidden" | "collapse"))
    })
}

fn text_len(node: &Node) -> usize {
    match &node.data {
        NodeData::Text { contents } => contents
            .borrow()
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .count(),
        NodeData::Element { name, .. }
            if matches!(
                name.local.as_ref(),
                "script" | "style" | "noscript" | "template"
            ) =>
        {
            0
        }
        _ => node
            .children
            .borrow()
            .iter()
            .map(|child| text_len(child))
            .sum(),
    }
}

fn element_attr(node: &Node, name: &str) -> Option<String> {
    let NodeData::Element { attrs, .. } = &node.data else {
        return None;
    };
    attrs
        .borrow()
        .iter()
        .find(|attr| attr.name.local.as_ref() == name)
        .map(|attr| attr.value.to_string())
}

fn has_hidden_attribute(node: &Node) -> bool {
    let NodeData::Element { attrs, .. } = &node.data else {
        return false;
    };
    attrs
        .borrow()
        .iter()
        .any(|attr| attr.name.local.as_ref() == "hidden")
}

fn meaningful_text_len(content: &str) -> usize {
    content.chars().filter(|ch| !ch.is_whitespace()).count()
}

fn lacks_meaningful_text(content: &str) -> bool {
    meaningful_text_len(content) == 0
}

/// The first base element with href wins, including an invalid href.
fn base_href(node: &Rc<Node>) -> Option<String> {
    if let NodeData::Element { name, attrs, .. } = &node.data {
        if name.local.as_ref() == "base" {
            if let Some(href) = attrs
                .borrow()
                .iter()
                .find(|attr| attr.name.local.as_ref() == "href")
            {
                return Some(href.value.to_string());
            }
        }
    }
    node.children.borrow().iter().find_map(base_href)
}

fn search_result_classes(url: &Url) -> Option<&'static [&'static str]> {
    match (url.host_str()?, url.path()) {
        ("bing.com" | "www.bing.com" | "cn.bing.com", "/search") => Some(&["b_algo"]),
        ("so.com" | "www.so.com", "/s") => Some(&["res-list"]),
        ("sogou.com" | "www.sogou.com", "/web") => Some(&["vrwrap", "rb"]),
        ("duckduckgo.com" | "html.duckduckgo.com", "/html" | "/html/") => Some(&["result__body"]),
        _ => None,
    }
}

fn find_search_results(node: &Rc<Node>, classes: &[&str]) -> Vec<Rc<Node>> {
    if let NodeData::Element { attrs, .. } = &node.data {
        if attrs.borrow().iter().any(|attr| {
            attr.name.local.as_ref() == "class"
                && attr
                    .value
                    .split_ascii_whitespace()
                    .any(|class| classes.contains(&class))
        }) && has_title_link(node, LinkContext::SearchResult)
        {
            return vec![Rc::clone(node)];
        }
    }
    node.children
        .borrow()
        .iter()
        .flat_map(|child| find_search_results(child, classes))
        .collect()
}

fn is_heading(tag: &str) -> bool {
    matches!(tag, "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
}

#[derive(Clone, Copy)]
enum LinkContext {
    Document,
    SearchResult,
    ResultTitle,
}

impl LinkContext {
    fn inside(self, tag: &str) -> Self {
        match self {
            Self::SearchResult if is_heading(tag) => Self::ResultTitle,
            _ => self,
        }
    }
}

fn has_title_link(node: &Rc<Node>, context: LinkContext) -> bool {
    let context = if let NodeData::Element { name, attrs, .. } = &node.data {
        let tag = name.local.as_ref();
        let context = context.inside(tag);
        if matches!(context, LinkContext::ResultTitle)
            && tag == "a"
            && attrs.borrow().iter().any(|attr| {
                attr.name.local.as_ref() == "href"
                    && !attr.value.is_empty()
                    && !attr.value.starts_with('#')
            })
        {
            return true;
        }
        context
    } else {
        context
    };
    node.children
        .borrow()
        .iter()
        .any(|child| has_title_link(child, context))
}

fn normalize_links(node: &Rc<Node>, base_url: &Url, context: LinkContext) {
    let context = if let NodeData::Element { name, .. } = &node.data {
        let tag = name.local.as_ref();
        let context = context.inside(tag);
        if tag == "a" {
            rewrite_anchor(node, base_url, context);
        }
        context
    } else {
        context
    };
    for child in node.children.borrow().iter() {
        normalize_links(child, base_url, context);
    }
}

fn rewrite_anchor(node: &Node, base_url: &Url, context: LinkContext) {
    let NodeData::Element { attrs, .. } = &node.data else {
        return;
    };
    let mut attrs = attrs.borrow_mut();
    let direct = match context {
        LinkContext::Document | LinkContext::SearchResult => None,
        LinkContext::ResultTitle => attrs
            .iter()
            .find(|attr| attr.name.local.as_ref() == "data-mdurl")
            .and_then(|attr| Url::parse(&attr.value).ok())
            .filter(is_http_url),
    };
    let Some(href) = attrs
        .iter_mut()
        .find(|attr| attr.name.local.as_ref() == "href")
    else {
        return;
    };
    if let Some(url) = direct.or_else(|| link_destination(base_url, &href.value)) {
        href.value = url.as_str().into();
    }
}

fn link_destination(page_url: &Url, href: &str) -> Option<Url> {
    let url = page_url.join(href).ok()?;
    if !is_http_url(&url) {
        return None;
    }
    Some(redirect_destination(&url).unwrap_or(url))
}

fn redirect_destination(url: &Url) -> Option<Url> {
    let target = match (url.host_str()?, url.path()) {
        ("bing.com" | "www.bing.com" | "cn.bing.com", "/ck/a") => {
            let (_, encoded) = url.query_pairs().find(|(key, _)| key == "u")?;
            URL_SAFE_NO_PAD
                .decode(encoded.strip_prefix("a1")?.trim_end_matches('='))
                .ok()
                .and_then(|bytes| String::from_utf8(bytes).ok())
        }
        ("google.com" | "www.google.com", "/url") => url
            .query_pairs()
            .find(|(key, _)| key == "q" || key == "url")
            .map(|(_, value)| value.into_owned()),
        ("duckduckgo.com" | "html.duckduckgo.com", "/l" | "/l/") => url
            .query_pairs()
            .find(|(key, _)| key == "uddg")
            .map(|(_, value)| value.into_owned()),
        _ => None,
    };
    target
        .and_then(|target| Url::parse(&target).ok())
        .filter(is_http_url)
}

fn format_success(status: reqwest::StatusCode, content: String) -> String {
    let characters = content.chars().count();
    format!(
        "HTTP {status} · {characters} chars\n\n{}",
        nonempty(content)
    )
}

fn nonempty(content: String) -> String {
    if content.trim().is_empty() {
        "(empty response)".into()
    } else {
        content
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        sync::mpsc,
    };

    use super::*;

    fn test_client() -> Client {
        Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
    }

    #[tokio::test]
    async fn keeps_using_a_private_proxy_for_public_destinations() {
        let (proxy, mut requests) =
            server(vec![response("200 OK", "text/plain", &[], "proxied")]).await;
        let url = parse_url("http://public.example/page").unwrap();
        let proxy_port = Url::parse(&proxy).unwrap().port().unwrap();
        let client = client_builder(&url)
            .proxy(reqwest::Proxy::all(format!("http://localhost:{proxy_port}")).unwrap())
            .build()
            .unwrap();

        let output = tokio::time::timeout(
            Duration::from_secs(5),
            fetch_public(&client, url, &CancellationToken::new()),
        )
        .await
        .unwrap()
        .unwrap();

        assert!(output.text.contains("proxied"));
        assert_eq!(
            output.receipt.as_deref(),
            Some(&ash_core::ToolResource::Url {
                url: "http://public.example/page".into()
            })
        );
        assert!(requests
            .recv()
            .await
            .unwrap()
            .starts_with("GET http://public.example/page HTTP/1.1"));
    }

    #[tokio::test]
    async fn filters_private_destination_dns_but_not_proxy_dns() {
        use reqwest::dns::Resolve as _;

        let destination = PublicResolver {
            target: "localhost".into(),
        };
        assert!(destination
            .resolve("localhost".parse().unwrap())
            .await
            .is_err());
        let proxy = PublicResolver {
            target: "public.example".into(),
        };
        assert!(proxy.resolve("localhost".parse().unwrap()).await.is_ok());
    }

    #[test]
    fn validates_urls_and_timeouts() {
        assert!(parse_url("https://user:pass@example.com").is_err());
        assert!(parse_url("https://example.com/path").is_ok());
        assert!(parse_url("file:///etc/passwd").is_err());

        assert!(parse_timeout(Some(0.0), Duration::from_mins(2)).is_err());
        assert!(parse_timeout(Some(121.0), Duration::from_mins(2)).is_err());
        assert_eq!(
            parse_timeout(Some(20.0), Duration::from_secs(10)).unwrap(),
            Duration::from_secs(10)
        );
    }

    #[test]
    fn rejects_private_and_local_addresses() {
        for url in [
            "http://127.0.0.1/",
            "http://localhost/page",
            "http://app.localhost/",
            "http://printer.local/",
            "http://10.1.2.3/",
            "http://192.168.1.1/",
            "http://169.254.169.254/latest",
            "http://100.64.0.1/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://[fc00::1]/",
            "http://[fe80::1]/",
        ] {
            let error = validate_public_url(&parse_url(url).unwrap())
                .unwrap_err()
                .to_string();
            assert!(error.contains("public address"), "{url}: {error}");
        }
        assert!(validate_public_url(&parse_url("https://example.com/docs").unwrap()).is_ok());
    }

    #[tokio::test]
    async fn refuses_a_loopback_server_before_connecting() {
        let (url, mut requests) =
            server(vec![response("200 OK", "text/plain", &[], "secret")]).await;

        let error = fetch_public(
            &test_client(),
            parse_url(&url).unwrap(),
            &CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();

        assert!(error.contains("public address"));
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn detects_static_client_side_redirects() {
        let page_url = Url::parse("https://example.com/docs/start").unwrap();
        let meta = r#"<meta HTTP-EQUIV=refresh content="0; URL='../install'">"#;
        assert_eq!(
            client_side_redirect_destination(meta, &page_url).unwrap(),
            Url::parse("https://example.com/install").unwrap()
        );

        let script = r#"<script>window.location.replace('/next');</script>"#;
        assert_eq!(
            client_side_redirect_destination(script, &page_url).unwrap(),
            Url::parse("https://example.com/next").unwrap()
        );
    }

    #[test]
    fn ignores_non_unconditional_script_redirects() {
        let page_url = Url::parse("https://example.com/docs/start").unwrap();
        for script in [
            r#"<script>function login(){location.href='/login'}</script>"#,
            r#"<script>// location.href = '/comment'</script>"#,
            r#"<script>if (loggedIn) location.replace('/login')</script>"#,
            r#"<script>const text = \"location.href = '/string'\";</script>"#,
            r#"<script>location.href='/prefix' + getPath();</script>"#,
            r#"<script>location.assign('/conditional') && render();</script>"#,
        ] {
            assert!(client_side_redirect_destination(script, &page_url).is_none());
        }
    }

    #[test]
    fn ignores_non_http_client_side_redirects() {
        let page_url = Url::parse("https://example.com/docs/start").unwrap();
        let script = r#"<script>location.href = 'javascript:alert(1)';</script>"#;
        assert!(client_side_redirect_destination(script, &page_url).is_none());
    }

    #[tokio::test]
    async fn follows_same_origin_client_side_redirects() {
        let body = r#"<meta http-equiv="refresh" content="0;url=/final"><p>stub</p>"#;
        let (url, _) = server(vec![
            response("200 OK", "text/html", &[], body),
            response("200 OK", "text/html", &[], "<h1>Final page</h1>"),
        ])
        .await;

        let output = fetch(
            &test_client(),
            parse_url(&url).unwrap(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();

        assert!(output.contains("# Final page"));
        assert!(!output.contains("stub"));
    }

    #[tokio::test]
    async fn follows_same_origin_http_redirects() {
        let (url, _) = server(vec![
            response("302 Found", "text/plain", &[("Location", "/final")], ""),
            response("200 OK", "text/plain", &[], "final body"),
        ])
        .await;

        let output = fetch(
            &test_client(),
            parse_url(&url).unwrap(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();

        assert!(output.contains("final body"));
    }

    #[tokio::test]
    async fn reports_cross_origin_http_redirects_without_following() {
        let (url, _) = server(vec![response(
            "302 Found",
            "text/plain",
            &[("Location", "https://other.example/page")],
            "",
        )])
        .await;

        let error = fetch(
            &test_client(),
            parse_url(&url).unwrap(),
            &CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();

        assert!(error.contains("another origin"));
        assert!(error.contains("https://other.example/page"));
    }

    #[tokio::test]
    async fn rejects_credentialed_http_redirect_targets() {
        let (url, _) = server(vec![response(
            "302 Found",
            "text/plain",
            &[("Location", "https://user:pass@example.com/page")],
            "",
        )])
        .await;

        let error = fetch(
            &test_client(),
            parse_url(&url).unwrap(),
            &CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();

        assert!(error.contains("must not include username or password"));
    }
    #[tokio::test]
    async fn rejects_http_redirects_without_location() {
        let (url, _) = server(vec![response("302 Found", "text/plain", &[], "")]).await;

        let error = fetch(
            &test_client(),
            parse_url(&url).unwrap(),
            &CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();

        assert!(error.contains("missing a Location header"));
    }
    #[tokio::test]
    async fn reports_empty_html_as_possible_javascript_page() {
        let body = "<html><head><script>render();</script></head><body></body></html>";
        let (url, _) = server(vec![response("200 OK", "text/html", &[], body)]).await;

        let error = fetch(
            &test_client(),
            parse_url(&url).unwrap(),
            &CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();

        assert!(error.contains("no meaningful text"));
        assert!(error.contains("may require JavaScript"));
    }

    #[tokio::test]
    async fn keeps_articles_that_mention_enabling_javascript() {
        let body = "<html><body><article><h1>API guide</h1><p>Enable JavaScript to use the interactive examples. The reference stays readable either way.</p></article></body></html>";
        let (url, _) = server(vec![response("200 OK", "text/html", &[], body)]).await;

        let output = fetch(
            &test_client(),
            parse_url(&url).unwrap(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();

        assert!(output.contains("Enable JavaScript to use the interactive examples."));
    }

    #[tokio::test]
    async fn reports_cross_origin_client_side_redirects_without_following() {
        let body = r#"<script>location.href = 'https://other.example/page';</script>"#;
        let (url, _) = server(vec![response("200 OK", "text/html", &[], body)]).await;

        let error = fetch(
            &test_client(),
            parse_url(&url).unwrap(),
            &CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();

        assert!(error.contains("another origin"));
        assert!(error.contains("https://other.example/page"));
    }
    #[test]
    fn success_summary_counts_characters_in_returned_content() {
        assert_eq!(
            format_success(reqwest::StatusCode::OK, "Ash 好".to_string()),
            "HTTP 200 OK · 5 chars\n\nAsh 好"
        );
        assert_eq!(
            format_success(reqwest::StatusCode::OK, String::new()),
            "HTTP 200 OK · 0 chars\n\n(empty response)"
        );
    }

    #[tokio::test]
    async fn converts_html_to_markdown_and_removes_scripts() {
        let body = "<html><body><h1>Hello</h1><p>Read <a href=\"https://example.com\">more</a>.</p><script>bad()</script></body></html>";
        let (url, _) = server(vec![response("200 OK", "text/html", &[], body)]).await;

        let output = fetch(
            &test_client(),
            parse_url(&url).unwrap(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();

        assert!(output.starts_with("HTTP 200 OK · "));
        assert!(output.contains("# Hello"));
        assert!(output.contains("[more](https://example.com/)"));
        assert!(!output.contains("bad()"));
    }

    #[tokio::test]
    async fn accepts_short_html_pages_with_text() {
        let (url, _) = server(vec![response(
            "200 OK",
            "text/html",
            &[],
            "<p>Hello world</p>",
        )])
        .await;

        let output = fetch(
            &test_client(),
            parse_url(&url).unwrap(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();

        assert!(output.contains("Hello world"));
    }

    #[test]
    fn search_pages_keep_titles_snippets_and_followable_links() {
        for (page, class) in [
            ("https://www.bing.com/search?q=test", "b_algo"),
            ("https://www.so.com/s?q=test", "res-list"),
            ("https://www.sogou.com/web?query=test", "vrwrap"),
            ("https://html.duckduckgo.com/html/?q=test", "result__body"),
        ] {
            let url = Url::parse(page).unwrap();
            let html = format!(
                r#"<nav>navigation noise</nav>
                <div>related queries outside results</div>
                <div class="other {class}">
                  <h3><a href="/link?m=opaque%2B%2F">First title</a></h3>
                  <p>2026-10-05: a <strong>useful</strong> snippet.</p>
                  <cite><a href="/link?m=duplicate">source.example</a></cite>
                  <img src="/tracking.png" alt="thumbnail noise">
                </div>
                <div class="{class}">
                  <h3><a href="https://source.example/second">Second title</a></h3>
                  <p>Another snippet.</p>
                </div>
                <div class="{class}">
                  <h3>Suggestions</h3>
                  <a href="/search?q=related">related queries in a similar container</a>
                </div>
                <footer>pagination and footer noise</footer>"#
            );

            let output = convert_html(&html, &url).unwrap();

            assert!(output.contains("First title"), "{page}: {output}");
            assert!(output.contains("2026-10-05: a **useful** snippet."));
            assert!(output.contains(url.join("/link?m=opaque%2B%2F").unwrap().as_str()));
            assert!(output.contains("source.example"));
            assert!(output.contains("[Second title](https://source.example/second)"));
            assert!(output.contains("Another snippet."));
            assert!(!output.contains("noise"));
            assert!(output.contains("related queries outside results"));
            assert!(output.contains(url.join("/link?m=duplicate").unwrap().as_str()));
        }
    }

    #[test]
    fn mixed_search_layouts_preserve_answers_results_and_reference_links() {
        let url = Url::parse("https://www.bing.com/search?q=test").unwrap();
        let html = r#"<div class="b_algo">
            <h3><a href="https://source.example/known">Known result</a></h3>
            <p>Snippet with <a href="https://source.example/reference">supporting evidence</a>.</p>
        </div>
        <section><p>Featured answer with <a href="/citation">a citation</a>.</p></section>
        <div class="new-layout">
            <a href="https://source.example/new">Unknown result</a>
            <p>Important new snippet.</p>
        </div>"#;
        let output = convert_html(html, &url).unwrap();
        assert!(output.contains("[Known result](https://source.example/known)"));
        assert!(output.contains("[supporting evidence](https://source.example/reference)"));
        assert!(output.contains("Featured answer with [a citation](https://www.bing.com/citation)"));
        assert!(output.contains("[Unknown result](https://source.example/new)"));
        assert!(output.contains("Important new snippet."));
    }

    #[test]
    fn decodes_transparent_redirects_without_stripping_target_parameters() {
        let target = "https://source.example/post?id=7&sig=abc%2Bdef&utm_source=search";
        let bing = format!(
            "https://www.bing.com/ck/a?p=tracking&u=a1{}",
            URL_SAFE_NO_PAD.encode(target)
        );
        let mut google = Url::parse("https://www.google.com/url").unwrap();
        google.query_pairs_mut().append_pair("q", target);
        let mut duck = Url::parse("https://duckduckgo.com/l/").unwrap();
        duck.query_pairs_mut().append_pair("uddg", target);
        let page = Url::parse("https://www.bing.com/search?q=test").unwrap();

        for redirect in [&bing, google.as_str(), duck.as_str()] {
            assert_eq!(link_destination(&page, redirect).unwrap().as_str(), target);
        }
    }

    #[test]
    fn preserves_opaque_invalid_and_unrecognized_redirects() {
        let page = Url::parse("https://www.so.com/s?q=test").unwrap();
        for href in [
            "https://www.so.com/link?m=opaque%2B%2F%3D",
            "https://www.sogou.com/link?url=opaque",
            "https://www.bing.com/ck/a?u=a1invalid!",
            "https://www.bing.com/ck/a?p=missing-u",
            "https://www.google.com/url?q=javascript%3Aalert%281%29",
            "https://example.com/url?q=https%3A%2F%2Fsource.example",
        ] {
            assert_eq!(link_destination(&page, href).unwrap().as_str(), href);
        }
    }

    #[test]
    fn search_links_use_explicit_destinations_when_available() {
        let url = Url::parse("https://www.so.com/s?q=test").unwrap();
        let html = r#"<div class="res-list">
            <h3><a href="/link?m=opaque" data-mdurl="https://source.example/post?id=7">Title</a></h3>
            <p>Useful snippet.</p>
        </div>
        <div class="res-list">
            <h3><a href="/link?m=keep" data-mdurl="javascript:alert(1)">Other title</a></h3>
        </div>"#;

        let output = convert_html(html, &url).unwrap();

        assert!(output.contains("[Title](https://source.example/post?id=7)"));
        assert!(!output.contains("m=opaque"));
        assert!(output.contains("[Other title](https://www.so.com/link?m=keep)"));
    }

    #[test]
    fn unknown_search_layouts_keep_the_full_page() {
        let url = Url::parse("https://www.so.com/s?q=test").unwrap();
        let html = r#"<p>Please complete the challenge.</p>
            <div class="new-result-layout">
              <h3><a href="/link?m=opaque">Title in an unknown layout</a></h3>
              <p>Important snippet.</p>
            </div>
            <footer><a href="/help">Help</a></footer>"#;

        let output = convert_html(html, &url).unwrap();

        assert!(output.contains("Please complete the challenge."));
        assert!(output.contains("[Title in an unknown layout](https://www.so.com/link?m=opaque)"));
        assert!(output.contains("Important snippet."));
        assert!(output.contains("[Help](https://www.so.com/help)"));

        let output = convert_html(
            r#"<div class="res-list"><a href="/link?m=opaque">Unrecognized title layout</a></div>
                <footer>Important footer</footer>"#,
            &url,
        )
        .unwrap();
        assert!(output.contains("[Unrecognized title layout](https://www.so.com/link?m=opaque)"));
        assert!(output.contains("Important footer"));
    }

    #[test]
    fn preserves_sibling_articles_with_or_without_main() {
        let url = Url::parse("https://example.com/posts").unwrap();
        let articles = "<article><h2>First article title</h2><p>First article body.</p></article>\
            <article><h2>Second article title</h2><p>Second article body.</p></article>";
        for html in [articles.to_string(), format!("<main>{articles}</main>")] {
            let output = convert_html(&html, &url).unwrap();
            assert!(output.contains("First article body."), "{output}");
            assert!(output.contains("Second article body."), "{output}");
        }
    }

    #[test]
    fn article_pages_preserve_content_images_and_footer_citations() {
        let url = Url::parse("https://www.so.com/article").unwrap();
        let html = r#"<article class="res-list">
            <header><h1>Article title</h1></header>
            <p>Body <a href="/related">reference</a>.</p>
            <ul><li>One item</li></ul>
            <pre><code>sample();</code></pre>
            <img src="/diagram.png" alt="Diagram">
            <footer><a href="/sources">Citations</a></footer>
        </article>"#;

        let output = convert_html(html, &url).unwrap();

        assert!(output.contains("# Article title"));
        assert!(output.contains("Body [reference](https://www.so.com/related)."));
        assert!(output.contains("*   One item"));
        assert!(output.contains("sample();"));
        assert!(output.contains("![Diagram](/diagram.png)"));
        assert!(output.contains("[Citations](https://www.so.com/sources)"));
    }

    #[test]
    fn article_pages_omit_site_navigation_hidden_text_and_inline_images() {
        let url = Url::parse("https://example.com/docs/install").unwrap();
        let html = r#"<nav>site navigation</nav>
            <main>
              <h1>Install</h1>
              <p>Run <code>setup</code> before <a href="next">continuing</a>.</p>
              <div hidden>secret navigation</div>
              <p style="display: none">hidden advertisement</p>
              <img src="data:image/png;base64,AAAA" alt="tracking pixel">
            </main>
            <footer>site footer</footer>"#;

        let output = convert_html(html, &url).unwrap();

        assert!(output.contains("# Install"));
        assert!(output.contains("Run `setup` before [continuing](https://example.com/docs/next)."));
        assert!(!output.contains("site navigation"));
        assert!(!output.contains("secret navigation"));
        assert!(!output.contains("hidden advertisement"));
        assert!(!output.contains("tracking pixel"));
        assert!(!output.contains("site footer"));
    }

    #[test]
    fn removes_long_padding_edit_anchors_and_code_fence_theme() {
        let markdown = format!(
            "## Install&#x20;guide[​](https://example.com/install \"安装的直接链接\")\n| GPU{spaces}| V100{spaces}|\n| {dashes} | {dashes} |\n[](https://example.com/empty)\n\\[[edit](https://example.com/edit?action=edit)]\n![](https://camo.githubusercontent.com/{long})\n```bash theme={{\"theme\":\"latte\"}}\nkeep  spaces\n```\n",
            spaces = " ".repeat(40),
            dashes = "-".repeat(40),
            long = "x".repeat(180),
        );

        let output = compact_markdown(&markdown);

        assert!(output.contains("## Install guide"));
        assert!(output.contains("| GPU | V100 |"));
        assert!(output.contains("| --- | --- |"));
        assert!(output.contains("```bash\nkeep  spaces"));
        assert!(!output.contains("直接链接"));
        assert!(!output.contains("[]("));
        assert!(!output.contains("camo.githubusercontent.com"));
        assert!(!output.contains("theme="));
        assert!(!output.contains("action=edit"));
    }

    #[test]
    fn preserves_long_backtick_fence_length_and_inner_fences() {
        let markdown = "````bash theme={\"theme\":\"latte\"}\n```\nkeep  spaces\n````\n";

        let output = compact_markdown(markdown);

        assert_eq!(output, "````bash\n```\nkeep  spaces\n````");
    }

    #[test]
    fn preserves_literal_backtick_fences_in_html_code() {
        let url = Url::parse("https://example.com/article").unwrap();
        let output = convert_html(
            "<pre><code>`````\nlet parsed = true;\n`````</code></pre>",
            &url,
        )
        .unwrap();

        assert_eq!(output, "``````\n`````\nlet parsed = true;\n`````\n``````");
    }

    #[test]
    fn relative_links_respect_the_document_base() {
        let url = Url::parse("https://example.com/article").unwrap();
        let output = convert_html(
            r#"<head><base href="https://source.example/posts/"></head>
                <body><a href="next">Next</a></body>"#,
            &url,
        )
        .unwrap();

        assert!(output.contains("[Next](https://source.example/posts/next)"));
    }

    #[test]
    fn only_the_first_base_with_href_controls_relative_links() {
        let url = Url::parse("https://example.com/posts/article").unwrap();
        for (first, expected) in [
            ("https://first.example/", "https://first.example/next"),
            ("http://[invalid", "https://example.com/posts/next"),
            ("javascript:alert(1)", "https://example.com/posts/next"),
        ] {
            let html = format!(
                r#"<head><base target="_blank"><base href="{first}">
                <base href="https://later.example/"></head><body><a href="next">Next</a></body>"#
            );
            let output = convert_html(&html, &url).unwrap();
            assert!(output.contains(&format!("[Next]({expected})")), "{output}");
        }
    }

    #[tokio::test]
    async fn relative_links_use_the_final_response_url() {
        let body = r#"<p><a href="next.html#section">Next</a></p>"#;
        let (url, _) = server(vec![
            response(
                "302 Found",
                "text/plain",
                &[("Location", "/articles/index.html")],
                "",
            ),
            response("200 OK", "text/html", &[], body),
        ])
        .await;
        let output = fetch(
            &test_client(),
            parse_url(&url).unwrap(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();

        let expected = Url::parse(&url)
            .unwrap()
            .join("/articles/next.html#section")
            .unwrap();
        assert!(output.contains(&format!("[Next]({expected})")));
    }

    #[tokio::test]
    async fn http_errors_omit_the_url() {
        let (url, _) = server(vec![response(
            "404 Not Found",
            "text/plain",
            &[],
            "missing",
        )])
        .await;

        let error = fetch(
            &test_client(),
            parse_url(&url).unwrap(),
            &CancellationToken::new(),
        )
        .await
        .unwrap_err()
        .to_string();

        assert!(error.contains("HTTP 404 Not Found"));
        assert!(!error.contains(&url));
    }

    #[tokio::test]
    async fn rejects_declared_oversized_responses_without_reading_the_body() {
        let raw = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            MAX_RESPONSE_BYTES + 1
        );
        let (url, _) = server(vec![raw]).await;

        let error = fetch(
            &test_client(),
            parse_url(&url).unwrap(),
            &CancellationToken::new(),
        )
        .await
        .unwrap_err();

        assert!(error.to_string().contains("5MB limit"));
    }

    #[tokio::test]
    async fn cancelled_fetch_returns_cancelled() {
        let body = "<html><body><p>slow</p></body></html>";
        let (url, _) = server(vec![response("200 OK", "text/html", &[], body)]).await;
        let cancellation = CancellationToken::new();
        cancellation.cancel();

        let error = fetch(&test_client(), parse_url(&url).unwrap(), &cancellation)
            .await
            .unwrap_err();

        assert!(matches!(error, ToolError::Cancelled));
    }

    fn response(status: &str, content_type: &str, headers: &[(&str, &str)], body: &str) -> String {
        let mut rendered_headers = String::new();
        for (name, value) in headers {
            let _ = write!(rendered_headers, "{name}: {value}\r\n");
        }
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{rendered_headers}Connection: close\r\n\r\n{body}",
            body.len()
        )
    }

    async fn server(responses: Vec<String>) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel(responses.len());
        tokio::spawn(async move {
            for response in responses {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut chunk = [0_u8; 1024];
                while !request.ends_with(b"\r\n\r\n") {
                    let read = stream.read(&mut chunk).await.unwrap();
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&chunk[..read]);
                }
                let _ = tx
                    .send(String::from_utf8_lossy(&request).into_owned())
                    .await;
                stream.write_all(response.as_bytes()).await.unwrap();
                stream.shutdown().await.unwrap();
            }
        });
        (format!("http://{address}/page"), rx)
    }
}
