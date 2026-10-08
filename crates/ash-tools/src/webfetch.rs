use std::{rc::Rc, sync::Arc, time::Duration};

use ash_core::{define_tool, CancellationToken, Tool, ToolError};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use htmd::{HtmlToMarkdown, Node};
use markup5ever_rcdom::NodeData;
use reqwest::{header, Client, Response, Url};
use schemars::JsonSchema;
use serde::Deserialize;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_TIMEOUT: Duration = Duration::from_mins(2);
const MAX_RESPONSE_BYTES: usize = 5 * 1024 * 1024;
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
    let client = Client::new();
    define_tool(
        "webfetch",
        "Fetch an HTTP or HTTPS URL. HTML is converted to Markdown; recognized search pages omit navigation while preserving results, snippets, and reference links. Markdown and other textual responses are returned as text. Responses are limited to 5MB.",
        move |ctx, args: WebFetchArgs| {
            let client = client.clone();
            let deadline = ctx.require_deadline();
            let cancellation = ctx.cancellation;
            async move {
                let deadline = deadline?;
                crate::path::ensure_running(&cancellation, deadline)?;
                let url = parse_url(&args.url)?;
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                let timeout = parse_timeout(args.timeout, remaining)?;
                let request = async { fetch(&client, url, &cancellation).await };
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

async fn fetch(
    client: &Client,
    url: Url,
    cancellation: &CancellationToken,
) -> Result<String, ToolError> {
    let response = send(client, url).await?;
    let status = response.status();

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
    let content = if is_html(&content_type, &text) {
        html_to_markdown(text, page_url, cancellation).await?
    } else {
        text
    };
    Ok(format_success(status, content))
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
    let results = search_result_classes(page_url)
        .map(|classes| find_search_results(&tree, classes))
        .unwrap_or_default();
    let base_url = base_href(&tree)
        .and_then(|href| page_url.join(&href).ok())
        .filter(is_http_url)
        .unwrap_or_else(|| page_url.clone());
    let mut skip_tags = vec![
        "script", "style", "meta", "link", "noscript", "iframe", "object", "embed", "template",
        "canvas", "svg",
    ];
    if !results.is_empty() {
        skip_tags.extend(["nav", "footer", "search", "img"]);
    }
    let converter = HtmlToMarkdown::builder().skip_tags(skip_tags).build();
    // Preserve content in unfamiliar result layouts and featured answers even
    // when other results match our heuristics. Only recognized titles receive
    // search-specific destination hints.
    normalize_links(&tree, &base_url, LinkContext::Document);
    for node in results {
        normalize_links(&node, &base_url, LinkContext::SearchResult);
    }
    Ok(converter.tree_to_markdown(&tree))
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

    #[test]
    fn validates_urls_and_timeouts() {
        assert!(parse_url("https://example.com").is_ok());
        assert!(parse_url("file:///etc/passwd").is_err());
        assert!(parse_timeout(Some(0.0), Duration::from_mins(2)).is_err());
        assert!(parse_timeout(Some(121.0), Duration::from_mins(2)).is_err());
        assert_eq!(
            parse_timeout(Some(20.0), Duration::from_secs(10)).unwrap(),
            Duration::from_secs(10)
        );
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
            &Client::new(),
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
            &Client::new(),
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
            &Client::new(),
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
            &Client::new(),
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

        let error = fetch(&Client::new(), parse_url(&url).unwrap(), &cancellation)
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
