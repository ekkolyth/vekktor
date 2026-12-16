use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs as _};
use std::sync::Arc;
use std::time::Duration;

use futures::AsyncReadExt as _;
use gpui_kit::base::TestSupportExt as _;
use gpui_kit::component::label::Label;
use gpui_kit::component::{ActiveTheme as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, AppContext as _, BackgroundExecutor, Context, FutureExt as _, Image,
    InteractiveElement as _, IntoElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, img, px,
};
use http_client::http::header::{CONTENT_TYPE, LOCATION};
use http_client::{
    AsyncBody, HttpClient, HttpRequestExt as _, Method, RedirectPolicy, Request, Url,
};
use protocol::MessageId;
use protocol::Role;

use crate::ThreadView;
use crate::attachment_preview::image_format;
use crate::file_link::{Segment, open_external_link, segments};
use crate::preview_http::PreviewHttp;

/// How long one request, page or image, may take.
const FETCH_TIMEOUT: Duration = Duration::from_secs(5);
/// The most of a page or image that is read.
const BODY_LIMIT: u64 = 512 * 1024;
/// Redirects followed per fetch, each one checked like the first address.
const MAX_REDIRECTS: usize = 3;
/// Link previews loading at once; a thread full of links waits its turn instead of tying up the
/// background threads on blocking DNS lookups.
const MAX_PREVIEW_FETCHES: usize = 4;

/// Answers whether a URL may be fetched; `ThreadView` holds one so tests can stand in for DNS.
pub(crate) type HostCheck = fn(&Url) -> bool;

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct OgMeta {
    pub title: Option<String>,
    pub description: Option<String>,
    pub site_name: Option<String>,
    pub image: Option<String>,
}

pub(crate) enum LinkPreview {
    Loading,
    Ready {
        meta: OgMeta,
        image: Arc<Image>,
    },
    /// Blocked, failed or without an image: the link shows as plain text only.
    None,
}

/// The distinct `http` and `https` links of a reply in reading order, leaving out fenced
/// blocks and inline code.
pub(crate) fn collect_links(content: &str) -> Vec<String> {
    let mut links: Vec<String> = Vec::new();
    for segment in segments(content) {
        let Segment::Prose(mut rest) = segment else {
            continue;
        };
        while let Some(start) = ["http://", "https://"]
            .iter()
            .filter_map(|scheme| rest.find(scheme))
            .min()
        {
            let run = &rest[start..];
            let end = run
                .find(|c: char| c.is_whitespace() || matches!(c, ')' | '>' | '<'))
                .unwrap_or(run.len());
            let candidate =
                run[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', '\'', '"', '*', ']']);
            if Url::parse(candidate).is_ok_and(|url| url.host().is_some())
                && !links.iter().any(|link| link == candidate)
            {
                links.push(candidate.to_string());
            }
            rest = &run[end..];
        }
    }
    links
}

/// The attributes of the tag whose text follows `<meta`, and the index after its `>`.
fn tag_attributes(tag: &str) -> (Vec<(String, String)>, usize) {
    let bytes = tag.as_bytes();
    let mut attributes = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'>' => return (attributes, at + 1),
            byte if byte.is_ascii_whitespace() || byte == b'/' => at += 1,
            _ => {
                let name_start = at;
                while at < bytes.len()
                    && !bytes[at].is_ascii_whitespace()
                    && !matches!(bytes[at], b'=' | b'/' | b'>')
                {
                    at += 1;
                }
                let name = tag[name_start..at].to_ascii_lowercase();
                while at < bytes.len() && bytes[at].is_ascii_whitespace() {
                    at += 1;
                }
                if bytes.get(at) != Some(&b'=') {
                    continue;
                }
                at += 1;
                while at < bytes.len() && bytes[at].is_ascii_whitespace() {
                    at += 1;
                }
                let value = match bytes.get(at) {
                    Some(&quote @ (b'"' | b'\'')) => {
                        let start = at + 1;
                        let end = tag[start..]
                            .find(quote as char)
                            .map_or(tag.len(), |n| start + n);
                        at = (end + 1).min(tag.len());
                        &tag[start..end]
                    }
                    _ => {
                        let start = at;
                        while at < bytes.len()
                            && !bytes[at].is_ascii_whitespace()
                            && bytes[at] != b'>'
                        {
                            at += 1;
                        }
                        &tag[start..at]
                    }
                };
                attributes.push((name, decode_entities(value)));
            }
        }
    }
    (attributes, tag.len())
}

fn decode_entities(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        output.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let decoded = after.find(';').filter(|end| *end <= 8).and_then(|end| {
            let entity = &after[..end];
            let character = match entity {
                "amp" => Some('&'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "lt" => Some('<'),
                "gt" => Some('>'),
                _ => entity.strip_prefix('#').and_then(|number| {
                    match number.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok(),
                        None => number.parse().ok(),
                    }
                    .and_then(char::from_u32)
                }),
            };
            character.map(|character| (character, end))
        });
        match decoded {
            Some((character, end)) => {
                output.push(character);
                rest = &after[end + 1..];
            }
            None => {
                output.push('&');
                rest = after;
            }
        }
    }
    output.push_str(rest);
    output
}

/// The Open Graph title, description, site name and image of a page.
pub(crate) fn parse_og(html: &str) -> OgMeta {
    let lowered = html.to_ascii_lowercase();
    let mut meta = OgMeta::default();
    let mut at = 0;
    while let Some(found) = lowered[at..].find("<meta") {
        let tag_start = at + found + "<meta".len();
        let (attributes, length) = tag_attributes(&html[tag_start..]);
        at = tag_start + length;
        let attribute = |wanted: &str| {
            attributes
                .iter()
                .find(|(name, _)| name == wanted)
                .map(|(_, value)| value.as_str())
        };
        let (Some(key), Some(content)) = (
            attribute("property").or_else(|| attribute("name")),
            attribute("content"),
        ) else {
            continue;
        };
        let content = content.trim();
        if content.is_empty() {
            continue;
        }
        let slot = match key.to_ascii_lowercase().as_str() {
            "og:title" => &mut meta.title,
            "og:description" => &mut meta.description,
            "og:site_name" => &mut meta.site_name,
            "og:image" => &mut meta.image,
            _ => continue,
        };
        slot.get_or_insert_with(|| content.to_string());
    }
    meta
}

/// The last two labels of a host, or the whole host for an address.
fn site_of(url: &Url) -> Option<String> {
    match url.host()? {
        http_client::Host::Domain(domain) => {
            let labels: Vec<&str> = domain.split('.').collect();
            Some(labels[labels.len().saturating_sub(2)..].join("."))
        }
        address => Some(address.to_string()),
    }
}

/// The preview image's address when it is `https` and on the same site as the link.
pub(crate) fn safe_preview_image(link: &str, image: &str) -> Option<String> {
    let link = Url::parse(link).ok()?;
    let image = Url::parse(link.join(image).ok()?.as_str()).ok()?;
    (image.scheme() == "https" && site_of(&image)? == site_of(&link)?).then(|| image.to_string())
}

fn is_public_v4(address: Ipv4Addr) -> bool {
    let [first, second, third, _] = address.octets();
    !(address.is_loopback()
        || address.is_private()
        || address.is_link_local()
        || address.is_unspecified()
        || address.is_broadcast()
        || address.is_multicast()
        || address.is_documentation()
        || first == 0
        || (first == 100 && (64..128).contains(&second))
        || (first == 192 && second == 0 && third == 0)
        || (first == 198 && (18..20).contains(&second))
        || first >= 240)
}

fn is_public_v6(address: Ipv6Addr) -> bool {
    if let Some(mapped) = address.to_ipv4_mapped() {
        return is_public_v4(mapped);
    }
    let segments = address.segments();
    // 64:ff9b::/96 carries an IPv4 address in its last 32 bits.
    if segments[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        let [high, low] = [segments[6], segments[7]];
        return is_public_v4(Ipv4Addr::new(
            (high >> 8) as u8,
            high as u8,
            (low >> 8) as u8,
            low as u8,
        ));
    }
    !(address.is_loopback()
        || address.is_unspecified()
        || address.is_multicast()
        || segments[0] & 0xfe00 == 0xfc00
        || segments[0] & 0xffc0 == 0xfe80
        || (segments[0] == 0x2001 && segments[1] == 0x0db8))
}

/// False for loopback, private, link-local, unspecified, broadcast, multicast, documentation
/// and shared-address-space ranges, and for IPv4-mapped forms of them.
pub(crate) fn is_public_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_public_v4(address),
        IpAddr::V6(address) => is_public_v6(address),
    }
}

/// Resolves the URL's host and is true only when every address it names is public. Blocks.
pub(crate) fn resolves_public(url: &Url) -> bool {
    let Some(port) = url.port_or_known_default() else {
        return false;
    };
    match url.host() {
        Some(http_client::Host::Ipv4(address)) => is_public_v4(address),
        Some(http_client::Host::Ipv6(address)) => is_public_v6(address),
        Some(http_client::Host::Domain(domain)) => match (domain, port).to_socket_addrs() {
            Ok(addresses) => {
                let addresses: Vec<_> = addresses.collect();
                !addresses.is_empty()
                    && addresses
                        .iter()
                        .all(|address| is_public_address(address.ip()))
            }
            Err(_) => false,
        },
        None => false,
    }
}

/// GETs `url` and returns the content type and the first `BODY_LIMIT` bytes of the body.
/// Every address, redirects included, must pass `host_check`; no cookies are sent.
async fn fetch(
    http: &Arc<dyn HttpClient>,
    host_check: HostCheck,
    mut url: Url,
) -> Option<(Option<String>, Vec<u8>)> {
    for _ in 0..=MAX_REDIRECTS {
        if !matches!(url.scheme(), "http" | "https") || !host_check(&url) {
            return None;
        }
        let request = Request::builder()
            .method(Method::GET)
            .uri(url.as_str())
            .follow_redirects(RedirectPolicy::NoFollow)
            .body(AsyncBody::empty())
            .ok()?;
        let response = http.send(request).await.ok()?;
        let status = response.status();
        if status.is_redirection() {
            let location = response.headers().get(LOCATION)?.to_str().ok()?;
            url = url.join(location).ok()?;
            continue;
        }
        if !status.is_success() {
            return None;
        }
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let mut bytes = Vec::new();
        response
            .into_body()
            .take(BODY_LIMIT)
            .read_to_end(&mut bytes)
            .await
            .ok()?;
        return Some((content_type, bytes));
    }
    None
}

async fn fetch_within_timeout(
    http: &Arc<dyn HttpClient>,
    executor: &BackgroundExecutor,
    host_check: HostCheck,
    url: Url,
) -> Option<(Option<String>, Vec<u8>)> {
    fetch(http, host_check, url)
        .with_timeout(FETCH_TIMEOUT, executor)
        .await
        .ok()
        .flatten()
}

/// The page's Open Graph data and its image; `LinkPreview::None` for anything less.
async fn load_preview(
    http: Arc<dyn HttpClient>,
    executor: BackgroundExecutor,
    host_check: HostCheck,
    link: String,
) -> LinkPreview {
    let Ok(url) = Url::parse(&link) else {
        return LinkPreview::None;
    };
    let Some((_, page)) = fetch_within_timeout(&http, &executor, host_check, url).await else {
        return LinkPreview::None;
    };
    let meta = parse_og(&String::from_utf8_lossy(&page));
    let Some(image_url) = meta
        .image
        .as_deref()
        .and_then(|image| safe_preview_image(&link, image))
        .and_then(|image| Url::parse(&image).ok())
    else {
        return LinkPreview::None;
    };
    let Some(image) = load_image(&http, &executor, host_check, image_url).await else {
        return LinkPreview::None;
    };
    LinkPreview::Ready {
        meta,
        image: Arc::new(image),
    }
}

/// The image at `url` when it is a PNG, JPEG, GIF or WebP answered under the same host checks as
/// a page fetch.
pub(crate) async fn load_image(
    http: &Arc<dyn HttpClient>,
    executor: &BackgroundExecutor,
    host_check: HostCheck,
    url: Url,
) -> Option<Image> {
    let (content_type, bytes) = fetch_within_timeout(http, executor, host_check, url).await?;
    let format = content_type
        .as_deref()
        .and_then(|value| value.split(';').next())
        .and_then(|value| image_format(value.trim()))?;
    Some(Image::from_bytes(format, bytes))
}

impl ThreadView {
    /// Fetches each link of a finished reply the first time it appears; one fetch per link.
    pub(crate) fn ensure_link_previews(&mut self, cx: &mut Context<Self>) {
        let store = self.store(cx);
        let Some(transcript) = store.read(cx).transcript(self.thread_id) else {
            return;
        };
        let mut wanted: Vec<String> = Vec::new();
        let mut finished: Vec<MessageId> = Vec::new();
        for message in &transcript.messages {
            if message.role != Role::Assistant
                || message.streaming
                || self.link_scanned.contains(&message.id)
            {
                continue;
            }
            finished.push(message.id);
            for link in collect_links(&message.content) {
                if !self.link_previews.contains_key(&link) && !wanted.contains(&link) {
                    wanted.push(link);
                }
            }
        }
        self.link_scanned.extend(finished);
        for link in wanted {
            self.link_previews
                .insert(link.clone(), LinkPreview::Loading);
            self.queued_previews.push_back(link);
        }
        self.start_queued_previews(cx);
    }

    fn start_queued_previews(&mut self, cx: &mut Context<Self>) {
        while self.loading_previews < MAX_PREVIEW_FETCHES {
            let Some(link) = self.queued_previews.pop_front() else {
                return;
            };
            self.loading_previews += 1;
            let http = cx.default_global::<PreviewHttp>().0.clone();
            let executor = cx.background_executor().clone();
            let host_check = self.host_check;
            let task = cx.background_spawn(load_preview(http, executor, host_check, link.clone()));
            cx.spawn(async move |this, cx| {
                let preview = task.await;
                this.update(cx, |this, cx| {
                    this.loading_previews -= 1;
                    let ready = matches!(preview, LinkPreview::Ready { .. });
                    this.link_previews.insert(link.clone(), preview);
                    if ready {
                        this.remeasure_messages_with_link(&link, cx);
                    }
                    this.start_queued_previews(cx);
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
    }

    fn remeasure_messages_with_link(&mut self, link: &str, cx: &mut Context<Self>) {
        let store = self.store(cx);
        let Some(transcript) = store.read(cx).transcript(self.thread_id) else {
            return;
        };
        let affected: Vec<MessageId> = transcript
            .messages
            .iter()
            .filter(|message| {
                collect_links(&message.content)
                    .iter()
                    .any(|found| found == link)
            })
            .map(|message| message.id)
            .collect();
        for message in affected {
            self.remeasure_message(message, cx);
        }
    }
}

fn card(url: &str, meta: &OgMeta, image: Arc<Image>, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let target = url.to_string();
    let text = v_flex()
        .min_w_0()
        .children(meta.site_name.clone().map(|site_name| {
            Label::new(site_name)
                .text_xs()
                .text_color(theme.muted_foreground)
        }))
        .children(
            meta.title
                .clone()
                .map(|title| div().truncate().font_medium().child(Label::new(title))),
        )
        .children(meta.description.clone().map(|description| {
            div().line_clamp(2).child(
                Label::new(description)
                    .text_xs()
                    .text_color(theme.muted_foreground),
            )
        }));
    div()
        .id(SharedString::from(format!("link-preview-{url}")))
        .test_support()
        .cursor_pointer()
        .on_click(move |_, _, cx| open_external_link(&target, cx))
        .child(
            h_flex()
                .gap_3()
                .p_3()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .bg(theme.muted)
                .hover(|style| style.bg(theme.accent))
                .max_w(px(448.))
                .child(img(image).size_20().rounded(theme.radius))
                .child(text),
        )
        .into_any_element()
}

/// The cards of the links in a finished reply whose previews are ready.
pub(crate) fn cards(view: &ThreadView, content: &str, cx: &App) -> Vec<AnyElement> {
    let mut shown = HashSet::new();
    collect_links(content)
        .into_iter()
        .filter_map(|link| match view.link_previews.get(&link) {
            Some(LinkPreview::Ready { meta, image }) if shown.insert(link.clone()) => {
                Some(card(&link, meta, image.clone(), cx))
            }
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_distinct_links_outside_code() {
        let content = "[a](https://a.com) **https://b.com** and https://a.com,\n`https://c.com`\n```\nhttps://d.com\n```";
        assert_eq!(collect_links(content), ["https://a.com", "https://b.com"]);
    }

    #[test]
    fn links_inside_tilde_fences_and_longer_backtick_runs_are_code() {
        let content =
            "~~~\nhttps://a.com/x\n~~~\n`a``https://b.com/y``b` and ``c`https://c.com/z`d``";
        assert!(collect_links(content).is_empty());
        assert_eq!(collect_links("``a`` https://d.com/w"), ["https://d.com/w"]);
    }

    #[test]
    fn trims_trailing_punctuation_and_skips_other_schemes() {
        assert_eq!(collect_links("see https://a.com/x."), ["https://a.com/x"]);
        assert_eq!(
            collect_links("(https://a.com/x?y=1)!"),
            ["https://a.com/x?y=1"]
        );
        assert!(collect_links("mailto:a@b.com and ftp://a.com").is_empty());
    }

    #[test]
    fn preview_image_must_be_https_and_on_the_same_site() {
        let link = "https://github.com/x";
        assert!(safe_preview_image(link, "https://avatars.github.com/a.png").is_some());
        assert!(safe_preview_image(link, "https://github.com/a.png").is_some());
        assert_eq!(
            safe_preview_image(link, "/a.png").as_deref(),
            Some("https://github.com/a.png")
        );
        assert_eq!(safe_preview_image(link, "http://github.com/a.png"), None);
        assert_eq!(safe_preview_image(link, "https://evil.com/a.png"), None);
        assert_eq!(safe_preview_image(link, "https://"), None);
        assert_eq!(
            safe_preview_image("not a url", "https://github.com/a.png"),
            None
        );
    }

    #[test]
    fn only_public_addresses_pass() {
        for blocked in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fe80::1",
            "fd00::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "64:ff9b::7f00:1",
        ] {
            assert!(!is_public_address(blocked.parse().unwrap()), "{blocked}");
        }
        for allowed in ["93.184.216.34", "2606:4700::1111"] {
            assert!(is_public_address(allowed.parse().unwrap()), "{allowed}");
        }
    }

    #[test]
    fn local_hosts_do_not_resolve_public() {
        for blocked in [
            "http://127.0.0.1:8080/",
            "http://localhost/",
            "http://[::1]/",
        ] {
            assert!(!resolves_public(&Url::parse(blocked).unwrap()), "{blocked}");
        }
    }

    #[test]
    fn reads_open_graph_tags() {
        let html = r#"<html><head>
            <meta property="og:title" content="T &amp; U">
            <meta content='A &quot;d&quot; &#39;e&#39;' name='og:description'>
            <meta property="og:site_name" content="Site"/>
            <meta property="og:image" content="https://a.com/i.png">
            <meta name="viewport" content="width=device-width">
            </head></html>"#;
        assert_eq!(
            parse_og(html),
            OgMeta {
                title: Some("T & U".into()),
                description: Some("A \"d\" 'e'".into()),
                site_name: Some("Site".into()),
                image: Some("https://a.com/i.png".into()),
            }
        );
        assert_eq!(parse_og("<html><body>hi</body></html>"), OgMeta::default());
    }
}
