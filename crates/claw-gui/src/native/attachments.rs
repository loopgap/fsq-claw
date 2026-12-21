//! Local chat drafts use the same UTF-8 JSON envelope as the web composer.

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use claw_api::{
    ContentPart, ImageDetail, MAX_MULTIMODAL_INPUT_BYTES, MAX_MULTIMODAL_PARTS,
    budget::serialized_json_size, media::encode_image_base64,
};
use serde::Serialize;

use super::i18n::{Locale, translate, translate_args};

const MAX_TEXT_FILE_BYTES: usize = 512 * 1024;

/// Read a selection on a worker thread and return only its new parts, in selection order.
pub(super) fn read_files(
    paths: &[PathBuf],
    text: &str,
    existing: &[ContentPart],
    locale: Locale,
) -> Result<Vec<ContentPart>, String> {
    let mut remaining = remaining_bytes(text, existing, paths.len(), locale)?;
    let mut added = Vec::with_capacity(paths.len());
    for path in paths {
        // Appending to a nonempty JSON array also costs one comma.
        if !existing.is_empty() || !added.is_empty() {
            remaining = remaining
                .checked_sub(1)
                .ok_or_else(|| translate(locale, "attach.budgetError").to_string())?;
        }
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| translate(locale, "attach.nameUnrecognized").to_string())?;
        let part =
            read_file(path, name, remaining, locale).map_err(|error| format!("{name} {error}"))?;
        remaining -= serialized_json_size(&part, remaining)
            .map_err(|_| translate(locale, "attach.budgetError").to_string())?;
        added.push(part);
    }
    Ok(added)
}

/// Check a draft, including original input restored from a failed run.
pub(super) fn validate(text: &str, parts: &[ContentPart], locale: Locale) -> Result<(), String> {
    remaining_bytes(text, parts, 0, locale).map(|_| ())
}

fn remaining_bytes(
    text: &str,
    parts: &[ContentPart],
    adding: usize,
    locale: Locale,
) -> Result<usize, String> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Draft<'a> {
        content: &'a str,
        input_parts: &'a [ContentPart],
    }

    if parts.len().saturating_add(adding) > MAX_MULTIMODAL_PARTS {
        return Err(translate_args(
            locale,
            "attach.maxParts",
            &[("max", MAX_MULTIMODAL_PARTS.to_string())],
        ));
    }
    for (index, part) in parts.iter().enumerate() {
        part.validate().map_err(|_| {
            translate_args(
                locale,
                "attach.partInvalid",
                &[("index", (index + 1).to_string())],
            )
        })?;
    }
    let draft = Draft {
        content: text,
        input_parts: parts,
    };
    let used = serialized_json_size(&draft, MAX_MULTIMODAL_INPUT_BYTES)
        .map_err(|_| translate(locale, "attach.budgetError").to_string())?;
    Ok(MAX_MULTIMODAL_INPUT_BYTES - used)
}

fn read_file(
    path: &Path,
    name: &str,
    remaining: usize,
    locale: Locale,
) -> Result<ContentPart, String> {
    let extension = name.rsplit_once('.').map_or("", |(_, ext)| ext);
    let media_type = match extension.to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" | "jfif" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "md" => "text/markdown",
        "csv" => "text/csv",
        "css" => "text/css",
        "htm" | "html" => "text/html",
        "json" => "application/json",
        "js" => "application/javascript",
        "xml" => "application/xml",
        "svg" => "image/svg+xml",
        "c" | "cc" | "conf" | "cpp" | "env" | "go" | "h" | "hpp" | "ini" | "java" | "jsx"
        | "log" | "ps1" | "py" | "rb" | "rs" | "sh" | "sql" | "toml" | "ts" | "tsx" | "txt"
        | "yaml" | "yml" => "text/plain",
        _ => return Err(translate(locale, "attach.unsupported").to_string()),
    };
    if media_type.starts_with("image/") && media_type != "image/svg+xml" {
        let image = |data| ContentPart::ImageBase64 {
            media_type: media_type.into(),
            data,
            detail: Some(ImageDetail::Auto),
        };
        let overhead = serialized_json_size(&image(String::new()), remaining)
            .map_err(|_| translate(locale, "attach.budgetError").to_string())?;
        // Each four bytes of padded Base64 can carry at most three file bytes.
        let limit = (remaining - overhead) / 4 * 3;
        let bytes =
            read_regular_file(path, limit, translate(locale, "attach.budgetError"), locale)?;
        if bytes.is_empty() {
            return Err(translate(locale, "attach.emptyImage").to_string());
        }
        return Ok(image(encode_image_base64(&bytes)));
    }

    let bytes = read_regular_file(
        path,
        MAX_TEXT_FILE_BYTES,
        translate(locale, "attach.textTooLarge"),
        locale,
    )?;
    let mut text =
        String::from_utf8(bytes).map_err(|_| translate(locale, "attach.utf8").to_string())?;
    if text.starts_with('\u{feff}') {
        text.remove(0);
    }
    if text.is_empty() {
        text.push_str("(empty file)");
    }
    let part = ContentPart::FileText {
        name: name.into(),
        media_type: media_type.into(),
        text,
    };
    part.validate()
        .map_err(|_| translate(locale, "attach.partInvalidName").to_string())?;
    Ok(part)
}

fn read_regular_file(
    path: &Path,
    limit: usize,
    too_large: &str,
    locale: Locale,
) -> Result<Vec<u8>, String> {
    let read_error = |error: std::io::Error| {
        translate_args(locale, "attach.readFailed", &[("error", error.to_string())])
    };
    let metadata = fs::symlink_metadata(path).map_err(read_error)?;
    if !metadata.is_file() {
        return Err(translate(locale, "attach.regularFileOnly").to_string());
    }
    let size = metadata.len();
    if size > limit as u64 {
        return Err(too_large.to_string());
    }
    let file = File::open(path).map_err(read_error)?;
    let opened = file.metadata().map_err(read_error)?;
    if !opened.is_file() || opened.len() != size {
        return Err(translate(locale, "attach.changed").to_string());
    }
    let mut bytes = Vec::with_capacity(size as usize + 1);
    file.take(size + 1)
        .read_to_end(&mut bytes)
        .map_err(read_error)?;
    if bytes.len() as u64 != size {
        return Err(translate(locale, "attach.changed").to_string());
    }
    Ok(bytes)
}

/// Describe a part without exposing image data, URLs or internal identifiers.
#[must_use]
pub(super) fn label(part: &ContentPart, index: usize, locale: Locale) -> String {
    let number = index.saturating_add(1);
    match part {
        ContentPart::FileText { name, .. } => name.clone(),
        ContentPart::Text { .. } => translate_args(
            locale,
            "attach.textLabel",
            &[("number", number.to_string())],
        ),
        ContentPart::ImageUrl { .. }
        | ContentPart::ImageBase64 { .. }
        | ContentPart::ImageRef { .. } => translate_args(
            locale,
            "attach.imageLabel",
            &[("number", number.to_string())],
        ),
    }
}

pub(super) fn display_text(text: &str, parts: &[ContentPart], locale: Locale) -> String {
    let mut result = text.to_owned();
    for (index, part) in parts.iter().enumerate() {
        if !result.is_empty() {
            result.push('\n');
        }
        let label = label(part, index, locale);
        result.push_str(&translate_args(
            locale,
            "attach.attachmentPrefix",
            &[("label", label)],
        ));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCALE: Locale = Locale::ZhCn;

    #[test]
    fn selection_preserves_order_and_returns_only_new_parts() {
        let dir = std::env::temp_dir().join(format!("claw-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let notes = dir.join("笔记.md");
        let picture = dir.join("diagram.PNG");
        fs::write(&notes, "\u{feff}# 中文\n").unwrap();
        fs::write(&picture, [1, 2]).unwrap();
        let original = ContentPart::Text {
            text: "既有文本".into(),
        };
        let added = read_files(&[notes.clone(), picture.clone()], "", &[original], LOCALE).unwrap();
        assert_eq!(
            added,
            [
                ContentPart::FileText {
                    name: "笔记.md".into(),
                    media_type: "text/markdown".into(),
                    text: "# 中文\n".into(),
                },
                ContentPart::ImageBase64 {
                    media_type: "image/png".into(),
                    data: "AQI=".into(),
                    detail: Some(ImageDetail::Auto),
                },
            ]
        );
        assert_eq!(label(&added[0], 1, LOCALE), "笔记.md");
        assert_eq!(label(&added[1], 2, LOCALE), "图片 3");
        validate("", &added, LOCALE).unwrap();

        // An exact fit includes Base64 padding and the comma after the previous part.
        let room = remaining_bytes("", &added, 0, LOCALE).unwrap();
        let mut text = "a".repeat(room);
        let selection = std::slice::from_ref(&picture);
        assert_eq!(
            read_files(selection, &text, &added[..1], LOCALE).unwrap(),
            added[1..]
        );
        text.push('a');
        assert!(
            read_files(selection, &text, &added[..1], LOCALE)
                .unwrap_err()
                .contains("8 MiB")
        );
        fs::remove_file(notes).unwrap();
        fs::remove_file(picture).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn rejects_entire_selection_for_unsupported_invalid_or_oversized_files() {
        let dir = std::env::temp_dir().join(format!("claw-{}.txt", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let text = dir.join("empty.txt");
        let image = dir.join("large.jpg");
        fs::write(&text, []).unwrap();
        let added = read_files(std::slice::from_ref(&text), "", &[], LOCALE).unwrap();
        assert!(matches!(&added[0], ContentPart::FileText { text, .. } if text == "(empty file)"));
        let error =
            read_files(&[text.clone(), dir.join("unknown.bin")], "", &[], LOCALE).unwrap_err();
        assert!(error.contains("unknown.bin"));
        assert!(
            read_files(std::slice::from_ref(&dir), "", &[], LOCALE)
                .unwrap_err()
                .contains("普通文件")
        );
        fs::write(&text, [0xff]).unwrap();
        assert!(
            read_files(std::slice::from_ref(&text), "", &[], LOCALE)
                .unwrap_err()
                .contains("UTF-8")
        );
        File::create(&text)
            .unwrap()
            .set_len(MAX_TEXT_FILE_BYTES as u64 + 1)
            .unwrap();
        assert!(
            read_files(std::slice::from_ref(&text), "", &[], LOCALE)
                .unwrap_err()
                .contains("512 KiB")
        );
        File::create(&image)
            .unwrap()
            .set_len((MAX_MULTIMODAL_INPUT_BYTES / 4 * 3) as u64)
            .unwrap();
        assert!(
            read_files(std::slice::from_ref(&image), "", &[], LOCALE)
                .unwrap_err()
                .contains("8 MiB")
        );
        fs::remove_file(text).unwrap();
        fs::remove_file(image).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn restored_parts_use_the_complete_utf8_json_budget_and_shared_validation() {
        let text = "中\n\"";
        validate(text, &[], LOCALE).unwrap();
        let parts = [
            ContentPart::Text {
                text: "原文".into(),
            },
            ContentPart::ImageUrl {
                url: "https://example.org/image".into(),
                detail: None,
            },
        ];
        let draft = serde_json::json!({"content": text, "inputParts": parts});
        assert_eq!(
            remaining_bytes(text, &parts, 0, LOCALE).unwrap(),
            MAX_MULTIMODAL_INPUT_BYTES - draft.to_string().len()
        );
        assert_eq!(label(&parts[0], 0, LOCALE), "文本 1");
        assert_eq!(label(&parts[1], 1, LOCALE), "图片 2");
        let full = vec![parts[0].clone(); MAX_MULTIMODAL_PARTS];
        validate("", &full, LOCALE).unwrap();
        assert!(
            read_files(&["extra.txt".into()], "", &full, LOCALE)
                .unwrap_err()
                .contains("最多")
        );
        assert!(
            validate(
                "",
                &[ContentPart::ImageBase64 {
                    media_type: "image/png".into(),
                    data: "bad".into(),
                    detail: None,
                }],
                LOCALE,
            )
            .is_err()
        );
        assert!(
            validate(
                "",
                &[ContentPart::ImageRef {
                    reference: claw_api::media::MediaRef {
                        id: "private".into(),
                        mime_type: "image/jpeg".into(),
                        length: 1,
                        sha256: String::new(),
                    },
                    original_sha256: String::new(),
                    request_sha256: String::new(),
                    detail: None,
                }],
                LOCALE,
            )
            .is_err()
        );
    }
}
