use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use gpui_kit::{App, AppContext as _, Image, ImageSource, SharedUri};
use http_client::Url;

use crate::link_preview::{HostCheck, load_image};
use crate::preview_http::PreviewHttp;

enum ImageLoad {
    Loading,
    Ready(Arc<Image>),
    Failed,
}

/// The images of rendered Markdown, fetched only from hosts that pass the `HostCheck`, so a reply
/// or a viewed file can't make the client request a loopback, private or link-local address.
/// Only `http` and `https` images load; anything else, a `data:` URL included, never paints.
#[derive(Clone, Default)]
pub(crate) struct MarkdownImages {
    loads: Arc<Mutex<HashMap<SharedUri, ImageLoad>>>,
}

impl MarkdownImages {
    /// The resolver a `TextView` takes through `image_source`.
    pub(crate) fn resolver(
        &self,
        host_check: HostCheck,
    ) -> impl Fn(&SharedUri) -> ImageSource + Send + Sync + 'static {
        let images = self.clone();
        move |uri| images.source(host_check, uri)
    }

    fn source(&self, host_check: HostCheck, uri: &SharedUri) -> ImageSource {
        if let Some(ImageLoad::Ready(image)) = self.loads.lock().unwrap().get(uri) {
            return ImageSource::Image(image.clone());
        }
        let images = self.clone();
        let uri = uri.clone();
        // Only a painted image has an `App` to start the fetch on, so painting starts it.
        ImageSource::Custom(Arc::new(move |_, cx| {
            images.start(host_check, &uri, cx);
            None
        }))
    }

    fn start(&self, host_check: HostCheck, uri: &SharedUri, cx: &mut App) {
        let url = {
            let mut loads = self.loads.lock().unwrap();
            if loads.contains_key(uri) {
                return;
            }
            let url = Url::parse(uri).ok();
            let state = if url.is_some() {
                ImageLoad::Loading
            } else {
                ImageLoad::Failed
            };
            loads.insert(uri.clone(), state);
            url
        };
        let Some(url) = url else {
            return;
        };
        let http = cx.default_global::<PreviewHttp>().0.clone();
        let executor = cx.background_executor().clone();
        let load =
            cx.background_spawn(async move { load_image(&http, &executor, host_check, url).await });
        let loads = self.loads.clone();
        let uri = uri.clone();
        cx.spawn(async move |cx| {
            let result = match load.await {
                Some(image) => ImageLoad::Ready(Arc::new(image)),
                None => ImageLoad::Failed,
            };
            loads.lock().unwrap().insert(uri, result);
            cx.update(|cx| cx.refresh_windows());
        })
        .detach();
    }

    #[cfg(test)]
    pub(crate) fn outcome(&self, uri: &str) -> &'static str {
        match self
            .loads
            .lock()
            .unwrap()
            .get(&SharedUri::from(uri.to_string()))
        {
            None => "not requested",
            Some(ImageLoad::Loading) => "loading",
            Some(ImageLoad::Ready(_)) => "ready",
            Some(ImageLoad::Failed) => "failed",
        }
    }
}
