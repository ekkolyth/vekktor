/// Per message; the app refuses more before uploading and the daemon refuses them again.
pub const MAX_ATTACHMENTS: usize = 10;
pub const MAX_ATTACHMENT_BYTES: u64 = 20 * 1024 * 1024;
pub const TOO_MANY_ATTACHMENTS: &str = "Attach up to 10 files.";
pub const ATTACHMENT_TOO_LARGE: &str = "Files can be up to 20 MiB.";

/// Extension → MIME type of every image the providers take natively (EkkoOS `isImageInput`).
pub const IMAGE_TYPES: [(&str, &str); 5] = [
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
];

pub fn is_image(mime: &str) -> bool {
    IMAGE_TYPES.iter().any(|(_, image)| *image == mime)
}

/// The image MIME type for a file name, by its extension.
pub fn image_mime_for(name: &str) -> Option<&'static str> {
    let (_, extension) = name.rsplit_once('.')?;
    IMAGE_TYPES
        .iter()
        .find(|(known, _)| known.eq_ignore_ascii_case(extension))
        .map(|(_, mime)| *mime)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_native_image_types_are_images() {
        for mime in ["image/png", "image/jpeg", "image/gif", "image/webp"] {
            assert!(is_image(mime), "{mime}");
        }
        assert!(!is_image("image/svg+xml"));
        assert!(!is_image("text/plain"));
    }

    #[test]
    fn image_types_follow_the_extension_in_any_case() {
        assert_eq!(image_mime_for("shot.PNG"), Some("image/png"));
        assert_eq!(image_mime_for("photo.jpg"), Some("image/jpeg"));
        assert_eq!(image_mime_for("photo.JPEG"), Some("image/jpeg"));
        assert_eq!(image_mime_for("anim.gif"), Some("image/gif"));
        assert_eq!(image_mime_for("pic.webp"), Some("image/webp"));
        assert_eq!(image_mime_for("diagram.svg"), None);
        assert_eq!(image_mime_for("README"), None);
    }
}
