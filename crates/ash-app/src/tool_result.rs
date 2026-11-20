//! The persisted result metadata is also the detail-read budget: image bytes are separate.
use ash_core::{Content, LineChanges, ToolOutput};
use serde::Serialize;

#[derive(Serialize)]
pub(crate) enum ResultMetadata<'a> {
    Ok(OutputMetadata<'a>),
    Err(&'a str),
}

#[derive(Serialize)]
pub(crate) struct OutputMetadata<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    changes: Option<LineChanges>,
    text: &'a str,
    attachments: Vec<ContentMetadata<'a>>,
}

#[derive(Serialize)]
enum ContentMetadata<'a> {
    Text(&'a str),
    Image {
        media_type: &'a str,
        data: &'static [u8],
    },
}

fn content(items: &[Content]) -> Vec<ContentMetadata<'_>> {
    items
        .iter()
        .map(|item| match item {
            Content::Text(text) => ContentMetadata::Text(text),
            Content::Image { media_type, .. } => ContentMetadata::Image {
                media_type,
                data: &[],
            },
        })
        .collect()
}

pub(crate) fn metadata(result: &Result<ToolOutput, String>) -> ResultMetadata<'_> {
    match result {
        Ok(output) => ResultMetadata::Ok(OutputMetadata {
            changes: output.changes,
            text: &output.text,
            attachments: content(&output.attachments),
        }),
        Err(error) => ResultMetadata::Err(error),
    }
}

#[cfg(test)]
pub(crate) fn check_size(result: &Result<ToolOutput, String>) -> Result<(), ash_core::AshError> {
    let mut size = ash_core::ByteCount(0);
    serde_json::to_writer(&mut size, &metadata(result))
        .map_err(|error| ash_core::AshError::Storage(error.into()))?;
    if size.0 > crate::DETAIL_BYTES {
        return Err(ash_core::AppError::PayloadTooLarge.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detail_budget_excludes_image_bytes_and_counts_json_escapes() {
        let image = Ok(ToolOutput::with_attachments(
            "small",
            vec![Content::Image {
                media_type: "image/png".into(),
                data: vec![0; 9 * 1024 * 1024].into(),
            }],
        ));
        assert!(check_size(&image).is_ok());
        let escaped = Ok(ToolOutput::with_attachments(
            "small",
            vec![Content::Text("\0".repeat(2 * 1024 * 1024))],
        ));
        assert!(matches!(
            check_size(&escaped),
            Err(ash_core::AshError::App(ash_core::AppError::PayloadTooLarge))
        ));
    }
}
