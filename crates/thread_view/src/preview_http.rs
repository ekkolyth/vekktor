use std::net::{SocketAddr, ToSocketAddrs as _};
use std::sync::Arc;
use std::time::Duration;

use futures::channel::oneshot;
use gpui_kit::Global;
use http_client::HttpClient;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest_client::ReqwestClient;

use crate::link_preview::is_public_address;

/// Keeps only the public addresses of `addresses`.
fn public_only(addresses: impl IntoIterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    addresses
        .into_iter()
        .filter(|address| is_public_address(address.ip()))
        .collect()
}

/// Resolves a host and drops every address that isn't public, so the connection can only go to an
/// address this check saw. A name left with no address fails to resolve.
pub(crate) struct PublicOnlyResolver;

impl Resolve for PublicOnlyResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        let (sender, receiver) = oneshot::channel();
        // The lookup blocks, and the runtime's one worker thread serves every other request.
        std::thread::spawn(move || {
            let lookup = (host.as_str(), 0)
                .to_socket_addrs()
                .map(public_only)
                .map_err(|error| error.to_string())
                .and_then(|addresses| {
                    if addresses.is_empty() {
                        Err(format!("{host} resolves to no public address"))
                    } else {
                        Ok(addresses)
                    }
                });
            sender.send(lookup).ok();
        });
        Box::pin(async move {
            let addresses = receiver.await?.map_err(std::io::Error::other)?;
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

/// The client for link previews and Markdown images. It uses [`PublicOnlyResolver`] for every
/// connection, skips proxies (a proxy would resolve the name itself), and keeps no cookies.
pub(crate) fn preview_client() -> ReqwestClient {
    reqwest::Client::builder()
        .use_rustls_tls()
        .dns_resolver(Arc::new(PublicOnlyResolver))
        .no_proxy()
        .connect_timeout(Duration::from_secs(10))
        .build()
        .expect("could not start the preview HTTP client")
        .into()
}

/// The HTTP client previews and Markdown images use, built on first use. Tests replace it with a
/// fake.
pub(crate) struct PreviewHttp(pub(crate) Arc<dyn HttpClient>);

impl Global for PreviewHttp {}

impl Default for PreviewHttp {
    fn default() -> Self {
        Self(Arc::new(preview_client()))
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::str::FromStr as _;

    use futures::executor::block_on;
    use reqwest::dns::Name;

    use super::*;

    fn resolve(host: &str) -> Option<Vec<std::net::SocketAddr>> {
        let name = Name::from_str(host).unwrap();
        block_on(PublicOnlyResolver.resolve(name))
            .ok()
            .map(Iterator::collect)
    }

    #[test]
    fn a_name_that_resolves_only_to_private_addresses_fails() {
        assert!(resolve("localhost").is_none());
    }

    #[test]
    fn a_public_address_passes_the_filter() {
        let addresses = resolve("93.184.216.34").unwrap();
        assert_eq!(addresses.len(), 1);
        assert_eq!(addresses[0].ip().to_string(), "93.184.216.34");
    }

    #[test]
    fn the_filter_drops_private_addresses_and_keeps_public_ones() {
        let mixed = ["10.0.0.1", "93.184.216.34", "127.0.0.1", "::1"]
            .map(|address| std::net::SocketAddr::new(address.parse().unwrap(), 0));
        let kept = public_only(mixed);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].ip().to_string(), "93.184.216.34");
    }

    #[test]
    fn the_client_never_connects_to_a_name_that_resolves_private() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let client = preview_client();
        let request = http_client::Request::builder()
            .uri(format!("http://localhost:{port}/"))
            .body(http_client::AsyncBody::empty())
            .unwrap();
        assert!(block_on(http_client::HttpClient::send(&client, request)).is_err());
        assert!(listener.accept().is_err(), "the listener saw a connection");
    }
}
