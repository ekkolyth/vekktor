use crate::{
    Prompt,
    messages::{
        FAILED_TO_RUN_TURN, IMAGE_INPUT_TOO_LARGE, IMAGE_MESSAGE_TOO_LARGE, UNSUPPORTED_IMAGE_MIME,
    },
    skills::{SkillRef, plan_claude_dispatch},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use claude_agent_sdk::UserMessage;
use serde_json::{Value, json};
use std::{io::Read as _, path::Path};

const MAX_IMAGE_BYTES: usize = 3_932_160;
const MAX_IMAGES_BASE64_BYTES: usize = 25_165_824;
const MAX_MESSAGE_BYTES: usize = MAX_IMAGES_BASE64_BYTES + 1024 * 1024;

/// The user message for `prompt`, or the text of the failure that stops the turn. The attachment
/// note follows the skill command, so it reaches the model once; only images are read here.
pub(super) fn user_message(
    prompt: &Prompt,
    skills: &[SkillRef],
    checklist_context: &str,
) -> Result<UserMessage, &'static str> {
    if prompt.text.trim() == "/compact"
        && prompt.images.is_empty()
        && prompt.attachment_text.is_empty()
    {
        return Ok(UserMessage::text("/compact".to_owned()));
    }
    let mut blocks: Vec<Value> = Vec::new();
    match plan_claude_dispatch(&prompt.text, skills) {
        Some(plan) => {
            if let Some(leading) = plan.leading_text {
                blocks.push(text_block(&leading));
            }
            blocks.push(text_block(&(plan.command_text + &prompt.attachment_text)));
        }
        None if !prompt.images.is_empty() || !checklist_context.is_empty() => {
            blocks.push(text_block(&(prompt.text.clone() + &prompt.attachment_text)));
        }
        None => {
            return Ok(UserMessage::text(
                prompt.text.clone() + &prompt.attachment_text,
            ));
        }
    }
    if !checklist_context.is_empty() {
        blocks.insert(0, text_block(checklist_context));
    }

    let mut encoded_bytes = 0;
    for path in &prompt.images {
        let media_type = media_type(path).ok_or(UNSUPPORTED_IMAGE_MIME)?;
        let image = read_image(path)?;
        encoded_bytes += 4 * image.len().div_ceil(3);
        if image.len() > MAX_IMAGE_BYTES || encoded_bytes > MAX_IMAGES_BASE64_BYTES {
            return Err(IMAGE_INPUT_TOO_LARGE);
        }
        blocks.push(json!({
            "type": "image",
            "source": {"type": "base64", "media_type": media_type, "data": STANDARD.encode(&image)},
        }));
    }
    let size = serde_json::to_vec(&blocks).map_or(usize::MAX, |bytes| bytes.len());
    if !prompt.images.is_empty() && size > MAX_MESSAGE_BYTES {
        return Err(IMAGE_MESSAGE_TOO_LARGE);
    }
    Ok(UserMessage::blocks(blocks))
}

fn text_block(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn media_type(path: &Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// Reads one byte past the limit, so an oversized file is told apart without loading all of it.
fn read_image(path: &Path) -> Result<Vec<u8>, &'static str> {
    let mut image = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| {
            file.take(MAX_IMAGE_BYTES as u64 + 1)
                .read_to_end(&mut image)
        })
        .map_err(|_| FAILED_TO_RUN_TURN)?;
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image_prompt(path: &Path) -> Prompt {
        Prompt {
            text: "look".into(),
            images: vec![path.to_owned()],
            ..Default::default()
        }
    }

    #[test]
    fn the_attachment_note_goes_once_after_the_skill_command() {
        let skills = [SkillRef {
            name: "commit".into(),
            description: None,
            path: "/skills/commit/SKILL.md".into(),
        }];
        let note = "\n\n[Attached file \"a.txt\" is saved at: /f/a.txt]";
        let prompt = Prompt {
            text: "use $commit now".into(),
            attachment_text: note.into(),
            ..Default::default()
        };
        assert_eq!(
            user_message(&prompt, &skills, ""),
            Ok(UserMessage::blocks(vec![
                text_block("use /commit now"),
                text_block(&format!("/commit now{note}")),
            ]))
        );
        let plain = Prompt {
            text: "hello".into(),
            attachment_text: note.into(),
            ..Default::default()
        };
        assert_eq!(
            user_message(&plain, &skills, ""),
            Ok(UserMessage::text(format!("hello{note}")))
        );
    }

    #[test]
    fn an_image_needs_a_known_type_and_fits_the_size_limit() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("a.PNG");
        std::fs::write(&png, [1, 2, 3]).unwrap();
        assert!(user_message(&image_prompt(&png), &[], "").is_ok());

        let bmp = dir.path().join("a.bmp");
        std::fs::write(&bmp, [1]).unwrap();
        assert_eq!(
            user_message(&image_prompt(&bmp), &[], "").err(),
            Some(UNSUPPORTED_IMAGE_MIME)
        );

        let big = dir.path().join("big.jpg");
        std::fs::write(&big, vec![0; MAX_IMAGE_BYTES + 1]).unwrap();
        assert_eq!(
            user_message(&image_prompt(&big), &[], "").err(),
            Some(IMAGE_INPUT_TOO_LARGE)
        );
    }
}
