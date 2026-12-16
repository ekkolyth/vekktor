/// Per message; the app refuses more before uploading and the daemon refuses them again.
pub const MAX_ATTACHMENTS: usize = 10;
pub const MAX_ATTACHMENT_BYTES: u64 = 20 * 1024 * 1024;
pub const TOO_MANY_ATTACHMENTS: &str = "Attach up to 10 files.";
pub const ATTACHMENT_TOO_LARGE: &str = "Files can be up to 20 MiB.";
pub const MAX_ATTACHMENT_NAME_LENGTH: usize = 255;
/// 3.75 MiB per image the providers take natively.
pub const MAX_NATIVE_IMAGE_BYTES: u64 = 3_932_160;
/// 18 MiB of images combined, counted as base64 (`4 * ceil(size / 3)` each).
pub const MAX_NATIVE_IMAGES_BASE64_BYTES: u64 = 25_165_824;
pub const IMAGE_LIMIT_ERROR: &str = "Images can be up to 3.75 MiB each and 18 MiB combined.";
pub const NAME_TOO_LONG: &str = "Filenames can be up to 255 characters.";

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

/// A file the user wants to attach, as the limit check sees it.
pub struct AttachmentFile<'a> {
    pub name: &'a str,
    pub mime: &'a str,
    pub size_bytes: u64,
}

/// The harness's limit check over the whole message's files, in its order: the count,
/// then per file the name length, the image caps (each image, then the base64 total) or
/// the 20 MiB cap. The message is refused with the first error.
pub fn attachment_limit_error(files: &[AttachmentFile<'_>]) -> Option<&'static str> {
    if files.len() > MAX_ATTACHMENTS {
        return Some(TOO_MANY_ATTACHMENTS);
    }
    let mut images_base64_bytes = 0;
    for file in files {
        if file.name.chars().count() > MAX_ATTACHMENT_NAME_LENGTH {
            return Some(NAME_TOO_LONG);
        }
        if is_image(file.mime) {
            images_base64_bytes += 4 * file.size_bytes.div_ceil(3);
            if file.size_bytes > MAX_NATIVE_IMAGE_BYTES
                || images_base64_bytes > MAX_NATIVE_IMAGES_BASE64_BYTES
            {
                return Some(IMAGE_LIMIT_ERROR);
            }
        } else if file.size_bytes > MAX_ATTACHMENT_BYTES {
            return Some(ATTACHMENT_TOO_LARGE);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_files(count: usize) -> Vec<AttachmentFile<'static>> {
        (0..count)
            .map(|_| AttachmentFile {
                name: "a.txt",
                mime: "text/plain",
                size_bytes: 1,
            })
            .collect()
    }

    fn png(size_bytes: u64) -> AttachmentFile<'static> {
        AttachmentFile {
            name: "p.png",
            mime: "image/png",
            size_bytes,
        }
    }

    #[test]
    fn eleven_files_are_too_many() {
        assert_eq!(
            attachment_limit_error(&text_files(11)),
            Some(TOO_MANY_ATTACHMENTS)
        );
        assert_eq!(attachment_limit_error(&text_files(10)), None);
    }

    #[test]
    fn a_256_character_name_is_refused() {
        let long = format!("{}.txt", "a".repeat(252));
        let longest = format!("{}.txt", "a".repeat(251));
        let file = |name| AttachmentFile {
            name,
            mime: "text/plain",
            size_bytes: 1,
        };
        assert_eq!(attachment_limit_error(&[file(&long)]), Some(NAME_TOO_LONG));
        assert_eq!(attachment_limit_error(&[file(&longest)]), None);
    }

    #[test]
    fn an_image_over_3_75_mib_is_refused() {
        assert_eq!(
            attachment_limit_error(&[png(3_932_161)]),
            Some(IMAGE_LIMIT_ERROR)
        );
        assert_eq!(attachment_limit_error(&[png(3_932_160)]), None);
    }

    #[test]
    fn images_over_18_mib_combined_base64_are_refused() {
        // each 3_932_160-byte PNG is 5_242_880 base64 bytes: four fit in 25_165_824, five don't
        let four: Vec<_> = (0..4).map(|_| png(3_932_160)).collect();
        let five: Vec<_> = (0..5).map(|_| png(3_932_160)).collect();
        assert_eq!(attachment_limit_error(&four), None);
        assert_eq!(attachment_limit_error(&five), Some(IMAGE_LIMIT_ERROR));
    }

    #[test]
    fn a_non_image_over_20_mib_is_refused() {
        let big = |size_bytes| AttachmentFile {
            name: "big.bin",
            mime: "application/octet-stream",
            size_bytes,
        };
        assert_eq!(
            attachment_limit_error(&[big(20 * 1024 * 1024 + 1)]),
            Some(ATTACHMENT_TOO_LARGE)
        );
        assert_eq!(attachment_limit_error(&[big(20 * 1024 * 1024)]), None);
    }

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
