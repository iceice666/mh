//! Reading public web pages. Each redirect is a new request with the same checks.

use std::net::IpAddr;
use std::time::Duration;

use html5ever::tokenizer::states::RawKind;
use html5ever::tokenizer::{BufferQueue, StartTag, Token, TokenSink, TokenSinkResult, Tokenizer};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{Client, Url, header, redirect};

const MAX_BODY: usize = 2 << 20;
const MAX_TEXT: usize = 32 << 10;
const MAX_REDIRECTS: usize = 5;
const LIMIT: Duration = Duration::from_secs(20);
const PRIVATE: &str = "web_fetch only accepts public internet addresses";

/// Exclude special-use ranges, including transition mechanisms that can encode
/// private IPv4 destinations. Only global unicast space is eligible for IPv6.
fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_documentation()
                && !matches!(
                    ip.octets(),
                    [0 | 224.., ..]
                        | [100, 64..=127, ..]
                        | [168, 63, 129, 16] // Azure host services
                        | [192, 0, 0, _]
                        | [192, 88, 99, _]
                        | [198, 18..=19, ..]
                )
        }
        IpAddr::V6(ip) => {
            let [first, second, ..] = ip.segments();
            (0x2000..=0x3fff).contains(&first)
                && !matches!(
                    (first, second),
                    (0x2001, 0..=0x1ff | 0xdb8) | (0x2002, _) | (0x3fff, 0..=0xfff)
                )
        }
    }
}

/// The connector gets these addresses directly. Resolving a name again after
/// checking it would give the server a chance to change the answer.
struct PublicDns;

impl Resolve for PublicDns {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let addresses: Vec<_> = tokio::net::lookup_host((name.as_str(), 0)).await?.collect();
            if addresses.iter().any(|address| !public(address.ip())) {
                return Err(PRIVATE.into());
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

fn check(url: &Url) -> Result<(), String> {
    if !matches!(url.scheme(), "http" | "https") || url.host().is_none() {
        return Err("web_fetch needs an HTTP or HTTPS URL".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("web_fetch does not accept credentials in URLs".into());
    }
    // The connector bypasses DNS for literal IP addresses. Url has already
    // normalized alternate IPv4 spellings such as 127.1 and 0x7f000001.
    let host = url.host_str().unwrap_or_default().trim_end_matches('.');
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        if !public(ip) {
            return Err(PRIVATE.into());
        }
    } else if !host.contains('.') || host.ends_with(".localhost") || host.ends_with(".local") {
        return Err(PRIVATE.into());
    }
    Ok(())
}

pub(crate) async fn fetch(url: &str) -> Result<String, String> {
    let client = Client::builder()
        .no_proxy()
        .dns_resolver(PublicDns)
        .redirect(redirect::Policy::none())
        .user_agent(concat!("mh/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|error| error.to_string())?;
    tokio::time::timeout(LIMIT, download(&client, url))
        .await
        .map_err(|_| "web_fetch timed out after 20 seconds".to_string())?
}

async fn download(client: &Client, input: &str) -> Result<String, String> {
    let mut url = Url::parse(input).map_err(|_| "invalid URL")?;
    for redirects in 0..=MAX_REDIRECTS {
        check(&url)?;
        let mut response = client
            .get(url.clone())
            .send()
            .await
            .map_err(|error| error.without_url().to_string())?;
        let status = response.status();
        if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            let location = response
                .headers()
                .get(header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or("missing or invalid redirect location")?;
            url = url.join(location).map_err(|_| "invalid redirect URL")?;
            continue;
        }
        if !status.is_success() {
            return Err(format!("web_fetch received HTTP {status}"));
        }
        let mime = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("text/plain");
        let mime = mime
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let html = matches!(mime.as_str(), "text/html" | "application/xhtml+xml");
        if !html
            && !mime.starts_with("text/")
            && mime != "application/json"
            && !mime.ends_with("+json")
        {
            return Err("web_fetch needs HTML or text content".into());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| e.without_url().to_string())?
        {
            if body.len() + chunk.len() > MAX_BODY {
                return Err("web_fetch response exceeds 2 MiB".into());
            }
            body.extend_from_slice(&chunk);
        }
        // Discard fragments and potentially signed query parameters from redirects.
        url.set_fragment(None);
        if redirects > 0 {
            url.set_query(None);
        }
        return tokio::task::spawn_blocking(move || render(&url, &body, html))
            .await
            .map_err(|_| "could not extract the page text")?;
    }
    Err("too many redirects".into())
}

fn render(url: &Url, bytes: &[u8], html: bool) -> Result<String, String> {
    if bytes.contains(&0) {
        return Err("web_fetch cannot read binary files".into());
    }
    let input = String::from_utf8_lossy(bytes);
    let text = if html {
        let mut queue = BufferQueue::default();
        queue.push_back(input.as_ref().into());
        let mut parser = Tokenizer::new(Page::default(), Default::default());
        let _ = parser.feed(&mut queue);
        parser.end();
        parser.sink.text
    } else {
        input.into_owned()
    };
    let text = text.trim();
    if text.is_empty() {
        return Err("the page has no readable text".into());
    }
    let mut out = format!("{url}\n\n{text}");
    if out.len() > MAX_TEXT {
        let note = "\n[truncated]";
        out.truncate(out.floor_char_boundary(MAX_TEXT - note.len()));
        out.push_str(note);
    }
    Ok(out)
}

/// Consume text in document order without building or recursing through a DOM.
/// The title comes first. Raw text mode keeps markup inside scripts out of the page.
#[derive(Default)]
struct Page {
    text: String,
    hidden: usize,
}

impl TokenSink for Page {
    type Handle = ();

    fn process_token(&mut self, token: Token, _: u64) -> TokenSinkResult<()> {
        match token {
            Token::TagToken(tag) => {
                let name = tag.name.as_ref();
                let start = tag.kind == StartTag;
                if matches!(
                    name,
                    "script" | "style" | "noscript" | "template" | "svg" | "iframe"
                ) {
                    if start && !tag.self_closing {
                        self.hidden += 1;
                        if name == "script" {
                            return TokenSinkResult::RawData(RawKind::ScriptData);
                        }
                        if matches!(name, "style" | "noscript" | "iframe") {
                            return TokenSinkResult::RawData(RawKind::Rawtext);
                        }
                    } else if !start {
                        self.hidden = self.hidden.saturating_sub(1);
                    }
                }
                if self.hidden == 0
                    && matches!(
                        name,
                        "title"
                            | "br"
                            | "hr"
                            | "div"
                            | "article"
                            | "section"
                            | "p"
                            | "li"
                            | "pre"
                            | "blockquote"
                            | "h1"
                            | "h2"
                            | "h3"
                            | "h4"
                            | "h5"
                            | "h6"
                            | "td"
                            | "th"
                            | "tr"
                    )
                {
                    if self.text.ends_with(' ') {
                        self.text.pop();
                    }
                    if !self.text.ends_with('\n') {
                        self.text.push('\n');
                    }
                }
                if start && matches!(name, "title" | "textarea") {
                    return TokenSinkResult::RawData(RawKind::Rcdata);
                }
            }
            Token::CharacterTokens(text) if self.hidden == 0 => {
                for ch in text.chars() {
                    if ch.is_whitespace() {
                        if !self.text.ends_with([' ', '\n']) {
                            self.text.push(' ');
                        }
                    } else if !ch.is_control() {
                        self.text.push(ch);
                    }
                }
            }
            _ => {}
        }
        TokenSinkResult::Continue
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn redirects_are_checked_before_connecting_and_do_not_leak_credentials() {
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = Client::builder()
            .no_proxy()
            .redirect(redirect::Policy::none())
            .resolve("example.org", server.local_addr().unwrap())
            .build()
            .unwrap();
        let serve = tokio::spawn(async move {
            for response in [
                "302 Found\r\nLocation: /page?token=secret\r\n",
                "200 OK\r\nContent-Type: text/html; charset=UTF-8\r\n\r\n<title>Page</title><p>Read me.",
                "303 See Other\r\nLocation: http://169.254.169.254/\r\n",
                "401 Unauthorized\r\n",
            ] {
                let (mut socket, _) = server.accept().await.unwrap();
                let mut request = [0; 1024];
                let count = socket.read(&mut request).await.unwrap();
                assert!(request[..count].starts_with(b"GET "));
                let reply = format!("HTTP/1.1 {response}\r\n");
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let page = "http://example.org/";
        assert_eq!(
            download(&client, page).await.unwrap(),
            "http://example.org/page\n\nPage\nRead me."
        );
        assert_eq!(download(&client, page).await.unwrap_err(), PRIVATE);
        assert!(
            download(&client, "http://example.org/?key=secret")
                .await
                .unwrap_err()
                .ends_with("401 Unauthorized")
        );
        serve.await.unwrap();
    }

    #[test]
    fn only_public_addresses_including_after_redirects() {
        let url = Url::parse("https://www.example.org/a/b").unwrap();
        check(&url).unwrap();
        check(&url.join("../text").unwrap()).unwrap();
        for target in [
            "file:///etc/passwd",
            "ftp://example.org",
            "https://user:key@example.org",
            "//localhost./",
            "//test.localhost",
            "//intranet",
            "//127.1",
            "//0x7f000001",
            "//2130706433",
            "//0.0.0.0",
            "//10.0.0.1",
            "//100.64.1.1",
            "//172.16.1.1",
            "//192.168.1.1",
            "//169.254.169.254",
            "//168.63.129.16",
            "//192.0.2.1",
            "//198.18.0.1",
            "//224.0.0.1",
            "//255.255.255.255",
            "//[::1]",
            "//[::ffff:127.0.0.1]",
            "//[fd00::1]",
            "//[fe80::1]",
            "//[64:ff9b::a00:1]",
            "//[2001:db8::1]",
            "//[2002:7f00:1::1]",
            "//[ff02::1]",
        ] {
            assert!(check(&url.join(target).unwrap()).is_err(), "{target}");
        }
        for host in ["//1.1.1.1", "//[2606:4700:4700::1111]"] {
            check(&url.join(host).unwrap()).unwrap();
        }
    }

    #[test]
    fn text_includes_title_and_decoded_entities_and_skips_scripts() {
        let url = Url::parse("https://example.org/").unwrap();
        let html = "<title>A &amp; B</title><script>if (a < b) alert(1)</script>
                    <style>p {color:red}</style><p>歡迎 <b>閱讀</b>！</p>
                    <template>ignored</template><div>one<br>two";
        assert_eq!(
            render(&url, html.as_bytes(), true).unwrap(),
            "https://example.org/\n\nA & B\n歡迎 閱讀！\none\ntwo"
        );
        let deep = format!("{}text", "<div>".repeat(20_000));
        assert!(
            render(&url, deep.as_bytes(), true)
                .unwrap()
                .ends_with("text")
        );
    }

    #[test]
    fn plain_text_is_bounded_at_a_character_boundary() {
        let url = Url::parse("https://example.org/").unwrap();
        assert!(render(&url, b"x\0y", false).is_err());
        assert!(render(&url, b"<script>x</script>", true).is_err());
        let result = render(&url, "例".repeat(MAX_TEXT).as_bytes(), false).unwrap();
        assert!(result.len() <= MAX_TEXT);
        assert!(result.ends_with("[truncated]"));
    }
}
