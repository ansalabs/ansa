//! Bounded, opt-in link metadata fetch.
//!
//! This is the only network path in the launcher. It runs on a dedicated
//! worker thread, never on GPUI's render path, and is limited to public
//! HTTP(S) hosts/ports, a short timeout, a bounded redirect count and a bounded
//! body/image size. Private, loopback and link-local targets are refused to
//! reduce SSRF exposure. DNS rebinding and a hostile origin are still residual
//! risks; the caller must treat all metadata as untrusted display text.

use std::io::Read;
use std::time::Duration;

use image::imageops::FilterType;
use url::{Host, Url};
use zed_reqwest::blocking::Client;

/// Maximum HTML bytes read from a page.
const MAX_HTML_BYTES: u64 = 512 * 1024;
/// Maximum image bytes read from a favicon or OpenGraph image.
const MAX_IMAGE_BYTES: u64 = 1024 * 1024;
/// Maximum decoded image edge.
const MAX_IMAGE_EDGE: u32 = 512;
/// Metadata string bounds.
const MAX_TITLE_CHARS: usize = 200;
const MAX_DESCRIPTION_CHARS: usize = 400;
const MAX_URL_CHARS: usize = 2048;

/// A decoded, bounded PNG preview image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewImage {
    pub source: std::sync::Arc<gpui::Image>,
    pub width: u32,
    pub height: u32,
}

/// Fetched text metadata for one link.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkMetadata {
    pub title: Option<String>,
    pub description: Option<String>,
    pub site_name: Option<String>,
    pub final_url: String,
}

/// Images fetched after the text metadata is already visible.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkImages {
    pub image: Option<PreviewImage>,
    pub favicon: Option<PreviewImage>,
    pub artwork_failed: bool,
}

/// Progressive result: text first, images second.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkStage {
    Metadata(LinkMetadata),
    Images(LinkImages),
}

fn client() -> Result<Client, String> {
    Client::builder()
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(4))
        .redirect(zed_reqwest::redirect::Policy::custom(|attempt| {
            // Revalidate every hop so a public URL cannot redirect into a
            // private/loopback target.
            if attempt.previous().len() < 3 && validate_target(attempt.url().as_str()).is_ok() {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .user_agent("Ansa/0.1 link-preview (local)")
        .build()
        .map_err(|error| format!("preview client: {error}"))
}

fn validate_target(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw).map_err(|_| "invalid URL".to_owned())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("only HTTP(S) links are previewed".to_owned());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("credentials in URLs are not previewed".to_owned());
    }
    if let Some(port) = url.port()
        && port != 80
        && port != 443
    {
        return Err("non-standard preview port refused".to_owned());
    }
    let blocked = match url.host() {
        Some(Host::Domain(domain)) => {
            let domain = domain.to_ascii_lowercase();
            domain == "localhost"
                || domain.ends_with(".localhost")
                || domain.ends_with(".local")
                || domain.ends_with(".internal")
        }
        Some(Host::Ipv4(address)) => {
            address.is_private()
                || address.is_loopback()
                || address.is_link_local()
                || address.is_unspecified()
                || address.is_broadcast()
        }
        Some(Host::Ipv6(address)) => {
            address.is_loopback()
                || address.is_unspecified()
                || address.is_unique_local()
                || address.is_unicast_link_local()
        }
        None => true,
    };
    if blocked {
        return Err("local/private preview target refused".to_owned());
    }
    Ok(url)
}

fn decoded_entity(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find('&') {
        output.push_str(&rest[..index]);
        rest = &rest[index..];
        let Some(end) = rest.find(';').filter(|end| *end <= 10) else {
            output.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..end];
        let replacement = match entity {
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" | "#39" => Some('\''),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "nbsp" => Some(' '),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                u32::from_str_radix(&entity[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
            }
            _ if entity.starts_with('#') => {
                entity[1..].parse::<u32>().ok().and_then(char::from_u32)
            }
            _ => None,
        };
        if let Some(value) = replacement {
            output.push(value);
            rest = &rest[end + 1..];
        } else {
            output.push('&');
            rest = &rest[1..];
        }
    }
    output.push_str(rest);
    output
}

fn bounded(value: &str, limit: usize) -> Option<String> {
    let mut value: String = decoded_entity(value).trim().chars().take(limit).collect();
    if value.is_empty() {
        return None;
    }
    if value.chars().count() == limit {
        value.push('…');
    }
    Some(value)
}

/// Extract the attributes of one opening tag.
fn tag_attributes(tag: &str) -> Vec<(String, String)> {
    let mut attributes = Vec::new();
    let mut rest = tag;
    while let Some(equal) = rest.find('=') {
        let name_end = equal;
        let name_start = rest[..name_end]
            .rfind(|character: char| character.is_whitespace() || character == '<')
            .map_or(0, |index| index + 1);
        let name = rest[name_start..name_end].trim().to_ascii_lowercase();
        rest = &rest[equal + 1..];
        rest = rest.trim_start();
        let Some(quote) = rest
            .chars()
            .next()
            .filter(|character| *character == '"' || *character == '\'')
        else {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let value = rest[..end].to_owned();
            rest = &rest[end..];
            if !name.is_empty() {
                attributes.push((name, decoded_entity(&value)));
            }
            continue;
        };
        let value_start = quote.len_utf8();
        let Some(end) = rest[value_start..].find(quote) else {
            break;
        };
        let value = &rest[value_start..value_start + end];
        rest = &rest[value_start + end + quote.len_utf8()..];
        if !name.is_empty() {
            attributes.push((name, decoded_entity(value)));
        }
    }
    attributes
}

fn meta_content(html: &str, keys: &[&str]) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let mut offset = 0;
    while let Some(index) = lower[offset..].find("<meta") {
        let start = offset + index;
        let Some(end) = html[start..].find('>') else {
            break;
        };
        let tag = &html[start..start + end];
        let attributes = tag_attributes(tag);
        let key = attributes
            .iter()
            .find(|(name, _)| name == "property" || name == "name")
            .map(|(_, value)| value.to_ascii_lowercase());
        if let Some(key) = key
            && keys.iter().any(|wanted| key == *wanted)
            && let Some((_, content)) = attributes.iter().find(|(name, _)| name == "content")
        {
            return Some(content.clone());
        }
        offset = start + end + 1;
    }
    None
}

fn html_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let open = lower[start..].find('>')? + start + 1;
    let end = lower[open..].find("</title>")? + open;
    Some(html[open..end].to_owned())
}

fn link_icon_href(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let mut offset = 0;
    let mut apple = None;
    while let Some(index) = lower[offset..].find("<link") {
        let start = offset + index;
        let Some(end) = html[start..].find('>') else {
            break;
        };
        let attributes = tag_attributes(&html[start..start + end]);
        let rel = attributes
            .iter()
            .find(|(name, _)| name == "rel")
            .map(|(_, value)| value.to_ascii_lowercase());
        let href = attributes
            .iter()
            .find(|(name, _)| name == "href")
            .map(|(_, value)| value.clone());
        if let (Some(rel), Some(href)) = (rel, href) {
            if rel.split_whitespace().any(|part| part == "icon") {
                return Some(href);
            }
            if rel.contains("apple-touch-icon") {
                apple = Some(href);
            }
        }
        offset = start + end + 1;
    }
    apple
}

fn fetch_html(client: &Client, url: &Url) -> Result<(Url, String), String> {
    let response = client
        .get(url.as_str())
        .header(
            "Accept",
            "text/html,application/xhtml+xml;q=0.9,text/plain;q=0.5",
        )
        .send()
        .map_err(|error| format!("request failed: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    let final_url = response.url().clone();
    // Repo README and other page body content can be large. The head is
    // usually near the start, so inspect only the bounded prefix.
    let body = read_html_head(response).map_err(|error| format!("read failed: {error}"))?;
    Ok((final_url, body))
}

fn read_html_head(reader: impl Read) -> std::io::Result<String> {
    const HEAD_END: &[u8] = b"</head>";
    let mut reader = reader.take(MAX_HTML_BYTES);
    let mut body = Vec::new();
    let mut chunk = [0; 8192];
    loop {
        let read = reader.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        let scan_from = body.len().saturating_sub(HEAD_END.len() - 1);
        body.extend_from_slice(&chunk[..read]);
        if let Some(end) = body[scan_from..]
            .windows(HEAD_END.len())
            .position(|window| window.eq_ignore_ascii_case(HEAD_END))
        {
            body.truncate(scan_from + end + HEAD_END.len());
            break;
        }
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// Rounds the alpha corners of a decoded image so GPUI's square image paint
/// cannot cover the card's rounded corners.
fn round_corners(image: &mut image::RgbaImage) {
    let (width, height) = image.dimensions();
    let edge = width.min(height);
    let radius = (edge / 12).clamp(4, 16);
    if radius < 2 || width <= radius * 2 || height <= radius * 2 {
        return;
    }
    let radius_f = f32::from(radius as u16);
    for y in 0..radius {
        for x in 0..radius {
            let dx = radius_f - (x as f32 + 0.5);
            let dy = radius_f - (y as f32 + 0.5);
            let distance = (dx * dx + dy * dy).sqrt();
            let coverage = (radius_f - distance + 0.5).clamp(0., 1.);
            if coverage >= 1. {
                continue;
            }
            let alpha = (coverage * 255.) as u8;
            let corners = [
                (x, y),
                (width - 1 - x, y),
                (x, height - 1 - y),
                (width - 1 - x, height - 1 - y),
            ];
            for (cx, cy) in corners {
                let pixel = image.get_pixel_mut(cx, cy);
                pixel.0[3] = ((u16::from(pixel.0[3]) * u16::from(alpha)) / 255) as u8;
            }
        }
    }
}

fn fetch_image(client: &Client, url: &Url) -> Option<PreviewImage> {
    let response = client
        .get(url.as_str())
        .header("Accept", "image/png,image/jpeg,image/webp,image/gif,image/bmp,image/x-icon,image/vnd.microsoft.icon,*/*;q=0.5")
        .send()
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_IMAGE_BYTES)
    {
        return None;
    }
    let mut body = Vec::new();
    response.take(MAX_IMAGE_BYTES).read_to_end(&mut body).ok()?;
    let mut reader = image::ImageReader::new(std::io::Cursor::new(body))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let decoded = reader.decode().ok()?;
    let decoded = if decoded.width() > MAX_IMAGE_EDGE || decoded.height() > MAX_IMAGE_EDGE {
        decoded.resize(MAX_IMAGE_EDGE, MAX_IMAGE_EDGE, FilterType::Lanczos3)
    } else {
        decoded
    };
    let (width, height) = (decoded.width(), decoded.height());
    let mut rgba = decoded.to_rgba8();
    round_corners(&mut rgba);
    let mut png = Vec::new();
    rgba.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(PreviewImage {
        source: std::sync::Arc::new(gpui::Image::from_bytes(gpui::ImageFormat::Png, png)),
        width,
        height,
    })
}

fn resolve(base: &Url, value: &str) -> Option<Url> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let url = Url::parse(value).or_else(|_| base.join(value)).ok()?;
    validate_target(url.as_str()).ok()
}

fn artwork_urls(base: &Url, html: &str) -> Vec<Url> {
    let mut urls = Vec::new();
    for key in [
        "og:image",
        "og:image:secure_url",
        "og:image:url",
        "twitter:image",
        "twitter:image:src",
    ] {
        if let Some(url) = meta_content(html, &[key]).and_then(|value| resolve(base, &value))
            && !urls.contains(&url)
        {
            urls.push(url);
        }
    }
    urls
}

/// Fetch bounded metadata and preview images for one public HTTP(S) URL.
///
/// The callback receives text metadata first so the card can render quickly,
/// then images once the parallel fetches finish.
pub fn fetch(raw_url: &str, mut on_stage: impl FnMut(LinkStage)) -> Result<(), String> {
    let base = validate_target(raw_url)?;
    let client = client()?;
    let (base, html) = fetch_html(&client, &base)?;
    let title = meta_content(&html, &["og:title", "twitter:title"])
        .and_then(|value| bounded(&value, MAX_TITLE_CHARS))
        .or_else(|| html_title(&html).and_then(|value| bounded(&value, MAX_TITLE_CHARS)));
    let description = meta_content(
        &html,
        &["og:description", "twitter:description", "description"],
    )
    .and_then(|value| bounded(&value, MAX_DESCRIPTION_CHARS));
    let site_name =
        meta_content(&html, &["og:site_name"]).and_then(|value| bounded(&value, MAX_TITLE_CHARS));
    let image_urls = artwork_urls(&base, &html);
    let favicon_url = link_icon_href(&html)
        .and_then(|value| resolve(&base, &value))
        .or_else(|| resolve(&base, "/favicon.ico"));
    on_stage(LinkStage::Metadata(LinkMetadata {
        title,
        description,
        site_name,
        final_url: base.as_str().chars().take(MAX_URL_CHARS).collect(),
    }));
    std::thread::scope(|scope| {
        let favicon_handle = favicon_url
            .as_ref()
            .map(|url| scope.spawn(|| fetch_image(&client, url)));
        let image = image_urls
            .iter()
            .take(2)
            .find_map(|url| fetch_image(&client, url));
        let artwork_failed = image.is_none() && !image_urls.is_empty();
        on_stage(LinkStage::Images(LinkImages {
            image,
            artwork_failed,
            favicon: None,
        }));
        let favicon = favicon_handle.and_then(|handle| handle.join().ok().flatten());
        if favicon.is_some() {
            on_stage(LinkStage::Images(LinkImages {
                favicon,
                ..Default::default()
            }));
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_open_graph_artwork_and_resolves_relative_fallbacks() {
        let page = Url::parse("https://example.test/repo/readme").unwrap();
        let html = r#"
            <meta name="twitter:image" content="https://cdn.example.test/twitter.png">
            <meta property="og:image" content="card.png">
            <meta property="og:image:secure_url" content="card.png">
        "#;
        let urls = artwork_urls(&page, html);
        assert_eq!(urls.len(), 2);
        assert_eq!(urls[0].as_str(), "https://example.test/repo/card.png");
        assert_eq!(urls[1].as_str(), "https://cdn.example.test/twitter.png");
    }

    #[test]
    fn reads_metadata_from_a_large_page_with_a_split_head_boundary() {
        let mut html = r#"<head><meta property="og:image" content="/card.png">"#.to_owned();
        html.push_str(&" ".repeat(8190 - html.len()));
        html.push_str("</HEAD><body>");
        html.push_str(&"x".repeat(MAX_HTML_BYTES as usize));
        let head = read_html_head(html.as_bytes()).unwrap();
        assert!(head.ends_with("</HEAD>"));
        assert_eq!(
            meta_content(&head, &["og:image"]).as_deref(),
            Some("/card.png")
        );
    }

    #[test]
    #[ignore = "requires live GitHub network access"]
    fn ansa_repo_returns_open_graph_artwork() {
        let mut artwork = None;
        fetch("https://github.com/ansahq/ansa", |stage| {
            if let LinkStage::Images(images) = stage
                && images.image.is_some()
            {
                artwork = images.image;
            }
        })
        .unwrap();
        assert!(artwork.is_some(), "GitHub repo artwork did not load");
    }

    #[test]
    fn private_and_non_http_targets_are_refused() {
        for url in [
            "http://localhost/",
            "http://127.0.0.1/",
            "http://[::1]/",
            "http://192.168.1.2/",
            "file:///etc/passwd",
            "https://user:pass@example.test/",
            "https://example.test:8443/",
        ] {
            assert!(validate_target(url).is_err(), "{url}");
        }
        assert!(validate_target("https://example.test/docs").is_ok());
    }

    #[test]
    fn metadata_and_entities_are_parsed_without_html_dependencies() {
        let html = r#"
            <html><head><title>Fallback &amp; title</title>
            <meta property="og:title" content="Ansa &quot;preview&quot;">
            <meta property="og:description" content="A &lt;bounded&gt; description">
            <meta property="og:image" content="/card.png">
            <link rel="icon" href="/icon.png">
            </head></html>
        "#;
        assert_eq!(
            meta_content(html, &["og:title"]).as_deref(),
            Some("Ansa \"preview\"")
        );
        assert_eq!(
            meta_content(html, &["og:description"]).as_deref(),
            Some("A <bounded> description")
        );
        assert_eq!(html_title(html).as_deref(), Some("Fallback &amp; title"));
        assert_eq!(link_icon_href(html).as_deref(), Some("/icon.png"));
        assert_eq!(decoded_entity("a &amp; b &#x41;"), "a & b A");
    }
}
