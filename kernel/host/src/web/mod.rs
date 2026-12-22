//! Public HTTP GET with validated, pinned DNS answers for each hop, and the HTTPS proxy of
//! a kernel ([`proxy`]), which checks its addresses the same way ([`Resolver`]).
mod html;
pub mod proxy;

use orcharness_kernel_core::harness::WebPage;
use reqwest::header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_TYPE, LOCATION};
use reqwest::{Client, StatusCode, Url};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_REDIRECTS: usize = 5;
const MAX_BODY: usize = 2 * 1024 * 1024;
const CUT: &str = "\n[Web content cut to max_chars.]";

/// Resolves a host for the machine to connect to: public addresses only, all of them or
/// none, so that a name that also leads into the machine or its network is refused.
#[derive(Clone, Default)]
struct Resolver {
    /// Where a test's names lead, and whether that address passes for a public one.
    #[cfg(test)]
    hosts: std::sync::Arc<std::collections::HashMap<String, (SocketAddr, bool)>>,
}

impl Resolver {
    #[cfg(test)]
    fn with_hosts<const N: usize>(hosts: [(&str, SocketAddr, bool); N]) -> Self {
        let hosts = hosts.map(|(host, address, public)| (host.to_owned(), (address, public)));
        Self {
            hosts: std::sync::Arc::new(hosts.into()),
        }
    }

    /// The addresses of `host`, checked: whoever connects uses these very answers, since a
    /// second lookup could rebind the name to a forbidden one.
    async fn public_addresses(&self, host: &str, port: u16) -> Result<Vec<SocketAddr>, String> {
        #[cfg(test)]
        if let Some((address, public)) = self.hosts.get(host) {
            return match public {
                true => Ok(vec![*address]),
                false => check_address(*address).map(|()| vec![*address]),
            };
        }
        // A name that never resolves (RFC 6761) answers so here, whatever the machine's DNS.
        #[cfg(test)]
        if host.ends_with(".invalid") {
            return Err("web host could not be resolved".into());
        }
        let addresses: Vec<_> = match host.trim_matches(['[', ']']).parse::<IpAddr>() {
            Ok(ip) => vec![(ip, port).into()],
            Err(_) => tokio::net::lookup_host((host, port))
                .await
                .map_err(|_| "web host could not be resolved")?
                .collect(),
        };
        if addresses.is_empty() {
            return Err("web host has no address".into());
        }
        for &address in &addresses {
            check_address(address)?;
        }
        Ok(addresses)
    }
}

fn check_address(address: SocketAddr) -> Result<(), String> {
    match public_address(address.ip()) {
        true => Ok(()),
        false => Err("web URL resolves to a refused address".into()),
    }
}

#[derive(Clone, Copy)]
struct FetchConfig {
    timeout: Duration,
    #[cfg(test)]
    loopback: Option<SocketAddr>,
}

pub fn fetch(
    url: &str,
    max_chars: usize,
    interrupted: &dyn Fn() -> bool,
) -> Result<WebPage, String> {
    FetchConfig {
        timeout: TIMEOUT,
        #[cfg(test)]
        loopback: None,
    }
    .run(url, max_chars, interrupted)
}

impl FetchConfig {
    fn run(
        self,
        url: &str,
        max_chars: usize,
        interrupted: &dyn Fn() -> bool,
    ) -> Result<WebPage, String> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| format!("web fetch could not start: {error}"))?;
        let result = runtime.block_on(async {
            tokio::select! {
                result = tokio::time::timeout(self.timeout, self.get(url, max_chars)) => {
                    result.map_err(|_| "web fetch timed out".to_owned())?
                }
                () = async {
                    while !interrupted() {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                } => Err("web fetch interrupted".into()),
            }
        });
        // A cancelled DNS lookup can still be finishing in tokio's blocking
        // pool. Dropping the runtime normally would wait past the deadline.
        runtime.shutdown_background();
        result
    }

    async fn get(self, url: &str, max_chars: usize) -> Result<WebPage, String> {
        let mut url = Url::parse(url).map_err(|_| "invalid web URL")?;
        for hop in 0..=MAX_REDIRECTS {
            validate_url(&url)?;
            url.set_fragment(None);
            let mut response = self
                .client(&url)
                .await?
                .get(url.clone())
                .header(ACCEPT_ENCODING, "identity")
                .send()
                .await
                .map_err(|error| format!("web GET failed: {}", error.without_url()))?;
            let status = response.status();
            if matches!(
                status,
                StatusCode::MOVED_PERMANENTLY
                    | StatusCode::FOUND
                    | StatusCode::SEE_OTHER
                    | StatusCode::TEMPORARY_REDIRECT
                    | StatusCode::PERMANENT_REDIRECT
            ) {
                if hop == MAX_REDIRECTS {
                    return Err("web fetch exceeded five redirects".into());
                }
                let location = response
                    .headers()
                    .get(LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .ok_or("web redirect has no valid Location")?;
                url = url
                    .join(location)
                    .map_err(|_| "web redirect has an invalid URL")?;
                continue;
            }
            let content_type = content_type(&response)?;
            if response
                .headers()
                .get(CONTENT_ENCODING)
                .is_some_and(|value| value != "identity")
            {
                return Err("web response uses an unsupported Content-Encoding".into());
            }
            if response
                .content_length()
                .is_some_and(|size| size > MAX_BODY as u64)
            {
                return Err("web response exceeds the 2 MiB body limit".into());
            }
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|error| {
                format!("web response could not be read: {}", error.without_url())
            })? {
                if chunk.len() > MAX_BODY - body.len() {
                    return Err("web response exceeds the 2 MiB body limit".into());
                }
                body.extend_from_slice(&chunk);
            }
            let body = String::from_utf8_lossy(&body);
            let (mut text, truncated) = match media_type(&content_type) {
                "text/html" | "application/xhtml+xml" => {
                    html::readable(&body, &url, max_chars).await
                }
                _ => match body.char_indices().nth(max_chars) {
                    Some((end, _)) => (body[..end].into(), true),
                    None => (body.into_owned(), false),
                },
            };
            if truncated {
                text.push_str(CUT);
            }
            return Ok(WebPage {
                status: status.as_u16(),
                url: url.into(),
                content_type,
                text,
                truncated,
            });
        }
        unreachable!("every redirect at the hop limit is refused")
    }

    async fn client(self, url: &Url) -> Result<Client, String> {
        let host = url.host_str().ok_or("web URL needs a host")?;
        let port = url.port_or_known_default().ok_or("web URL needs a port")?;
        let mut builder = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .referer(false);
        #[cfg(test)]
        if self.loopback.is_some_and(|allowed| {
            allowed.ip().is_loopback() && host == allowed.ip().to_string() && port == allowed.port()
        }) {
            return builder
                .build()
                .map_err(|error| format!("web client could not start: {error}"));
        }
        let addresses = Resolver::default().public_addresses(host, port).await?;
        if host.trim_matches(['[', ']']).parse::<IpAddr>().is_err() {
            builder = builder.resolve_to_addrs(host, &addresses);
        }
        builder
            .build()
            .map_err(|error| format!("web client could not start: {error}"))
    }
}

fn validate_url(url: &Url) -> Result<(), String> {
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return Err("web fetch accepts only HTTP and HTTPS URLs with a host".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("web URL must not contain credentials".into());
    }
    Ok(())
}

fn public_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => public_v4(ip),
        IpAddr::V6(ip) => {
            if let Some(mapped) = ip.to_ipv4_mapped() {
                return public_v4(mapped);
            }
            let [prefix, second, ..] = ip.segments();
            // Global unicast only. Disallow special-purpose and transition
            // ranges including Teredo, 6to4, documentation and IPv4 translation.
            prefix & 0xe000 == 0x2000
                && !(prefix == 0x2001 && (second < 0x200 || second == 0xdb8))
                && prefix != 0x2002
                && !(prefix == 0x3fff && second < 0x1000)
        }
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    !matches!(
        ip.octets(),
        [0 | 10 | 127 | 224..=255, ..]
            | [100, 64..=127, ..]
            | [169, 254, ..]
            | [172, 16..=31, ..]
            | [192, 168, ..]
            | [192, 0, 0 | 2, _]
            | [192, 88, 99, _]
            | [198, 18 | 19, ..]
            | [198, 51, 100, _]
            | [203, 0, 113, _]
            | [168, 63, 129, 16] // Azure platform virtual IP
    )
}

fn media_type(content_type: &str) -> &str {
    content_type.split(';').next().unwrap_or_default().trim()
}

fn content_type(response: &reqwest::Response) -> Result<String, String> {
    let header = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|header| header.to_str().ok())
        .ok_or("web response has no valid Content-Type")?;
    let media = media_type(header).to_ascii_lowercase();
    let text = matches!(
        media.as_str(),
        "text/html"
            | "text/plain"
            | "text/markdown"
            | "text/xml"
            | "text/json"
            | "application/json"
            | "application/xml"
            | "application/xhtml+xml"
            | "application/markdown"
    ) || media
        .strip_prefix("application/")
        .is_some_and(|subtype| subtype.ends_with("+json") || subtype.ends_with("+xml"));
    if !text {
        return Err("web response Content-Type is not supported text".into());
    }
    Ok(format!(
        "{media}{}",
        &header[header.find(';').unwrap_or(header.len())..]
    ))
}

#[cfg(test)]
mod tests;
