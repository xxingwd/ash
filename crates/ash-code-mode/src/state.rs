use ash_core::{Content, ToolOutput};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{collections::HashMap, sync::Arc};
use tokio::sync::Mutex;

const MAX_STORE: usize = 4 * 1024 * 1024;
const MAX_IMAGE_BYTES: usize = 4 * 1024 * 1024;

/// Branch-local JSON values. No QuickJS handles cross runtime boundaries.
#[derive(Clone, Default)]
pub struct Store(Arc<Mutex<HashMap<String, String>>>);

impl Store {
    pub fn is_empty(&self) -> bool {
        self.0.try_lock().is_ok_and(|values| values.is_empty())
    }

    // Called only on the blocking JS worker.
    pub(super) fn get(&self, key: String) -> Option<String> {
        self.0.blocking_lock().get(&key).cloned()
    }

    pub(super) fn put(&self, key: String, value: String) -> Result<(), &'static str> {
        let mut entries = self.0.blocking_lock();
        let bytes = entries
            .iter()
            .filter(|(k, _)| **k != key)
            .map(|(k, v)| k.len() + v.len())
            .sum::<usize>()
            + key.len()
            + value.len();
        if bytes > MAX_STORE || (entries.len() >= 1024 && !entries.contains_key(&key)) {
            return Err("script store limit exceeded");
        }
        entries.insert(key, value);
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Output {
    result: ToolOutput,
    text_bytes: usize,
    image_bytes: usize,
    images: usize,
}

impl Output {
    pub fn take(&mut self) -> ToolOutput {
        std::mem::take(&mut self.result)
    }

    pub fn charge(&mut self, bytes: usize) -> Result<(), &'static str> {
        if self.text_bytes + bytes > super::MAX_OUTPUT {
            return Err("text output exceeds 64 KiB");
        }
        self.text_bytes += bytes;
        Ok(())
    }

    pub fn text(&mut self, text: String) -> Result<(), &'static str> {
        let newline = !self.result.text.is_empty();
        self.charge(usize::from(newline) + text.len())?;
        if newline {
            self.result.text.push('\n');
        }
        self.result.text.push_str(&text);
        Ok(())
    }

    pub fn image(&mut self, value: String) -> Result<(), &'static str> {
        let image = if let Some(url) = value.strip_prefix("data:") {
            let (mime, payload) = url
                .split_once(";base64,")
                .ok_or("expected base64 image data URL")?;
            Content::Image {
                media_type: mime.to_owned(),
                data: STANDARD
                    .decode(payload)
                    .map_err(|_| "invalid base64 image")?
                    .into(),
            }
        } else {
            serde_json::from_str(&value).map_err(|_| "invalid image attachment")?
        };
        let Content::Image { data, .. } = &image else {
            return Err("expected image attachment");
        };
        image.validate().map_err(|_| "unsupported or empty image")?;
        if self.images >= 8 || self.image_bytes + data.len() > MAX_IMAGE_BYTES {
            return Err("image output limit exceeded");
        }
        self.images += 1;
        self.image_bytes += data.len();
        self.result.attachments.push(image);
        Ok(())
    }
}
