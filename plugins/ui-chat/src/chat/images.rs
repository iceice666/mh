//! Images in Markdown come from the workspace of the session, not the filesystem
//! of the window. A remote session uses the same path checks as a local one.

use std::path::{Component, Path, PathBuf};

use gpui::{Context, Entity, Image, ImageCacheError, ImageFormat, SharedUri};
use ui_native_api::on_runtime;
use url::Url;

use super::Chat;
use crate::row::Row;

/// Resolve escaped names and file URLs against the full cwd, not the abbreviated
/// path shown in the window. The workspace checks symlinks when opening the file.
fn image_path(cwd: &Path, uri: &str) -> Option<PathBuf> {
    let base = Url::from_directory_path(cwd).ok()?;
    let url = base.join(uri).ok()?;
    if url.scheme() != "file" || url.has_host() || uri.starts_with("//") {
        return None;
    }
    let file = url.to_file_path().ok()?;
    let path = file.strip_prefix(cwd).ok()?;
    if path.file_name().is_none() || path.components().any(|c| c == Component::ParentDir) {
        return None;
    }
    Some(path.to_path_buf())
}

impl Chat {
    pub(super) fn load_image(&self, row: &Entity<Row>, uri: SharedUri, cx: &mut Context<Self>) {
        let path = self
            .transcript
            .cwd
            .as_deref()
            .and_then(|cwd| image_path(cwd, &uri));
        let Some((session, path)) = self.session.clone().zip(path) else {
            let error = ImageCacheError::Asset("Not a workspace image".into());
            row.update(cx, |row, cx| row.set_image(uri, Err(error), cx));
            return;
        };
        let files = self.files.clone();
        let read = on_runtime(&self.plugin, async move {
            files.read_image(session, path).await
        });
        // A GIF can have hundreds of frames. Decode them off the UI thread.
        let renderer = cx.svg_renderer();
        let decoded = cx.background_executor().spawn(async move {
            let file = read.await??;
            let format = file
                .media_type()
                .and_then(ImageFormat::from_mime_type)
                .ok_or_else(|| anyhow::anyhow!("unsupported image"))?;
            Image::from_bytes(format, file.0).to_image_data(renderer)
        });
        let row = row.downgrade();
        cx.spawn(async move |_, cx| {
            let image = decoded.await.map_err(ImageCacheError::from);
            let _ = row.update(cx, |row, cx| row.set_image(uri, image, cx));
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_images_are_relative_to_the_session() {
        let cwd = Path::new("/work/my project");
        for url in [
            "target/shift%20one.gif",
            "./target/shift one.gif",
            "/work/my project/target/shift one.gif",
            "file:///work/my%20project/target/shift%20one.gif?v=2#test",
        ] {
            let path = image_path(cwd, url).unwrap();
            assert_eq!(path, Path::new("target/shift one.gif"), "{url}");
        }
        for url in [
            "../other.png",
            "%2e%2e/other.png",
            "..%2Fother.png",
            "/work/my project2/other.png",
            "file:///etc/hosts",
            "file://server/work/my%20project/p.png",
            "//server/work/my%20project/p.png",
            "https://localhost/work/my%20project/p.png",
            "http://example.com/p.png",
            "data:image/png;base64,abc",
            "",
        ] {
            assert_eq!(image_path(cwd, url), None, "{url}");
        }
    }
}
