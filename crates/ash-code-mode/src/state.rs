use ash_core::{Content, ToolOutput};
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{collections::HashMap, sync::Arc};
use tokio::sync::{Mutex, Semaphore, SemaphorePermit};

const MAX_STORE: usize = 4 * 1024 * 1024;
// Bound retained data across live and idle branches. Include an allowance for
// each map and key so many tiny stores cannot bypass the shared budget.
static STORE_BUDGET: Semaphore = Semaphore::const_new(64 * 1024 * 1024);
const STORE_COST: usize = 512;
const ENTRY_COST: usize = 128;

const MAX_IMAGE_BYTES: usize = 4 * 1024 * 1024;

/// Branch-local JSON values. No QuickJS handles cross runtime boundaries.
#[derive(Clone, Default)]
pub struct Store(Arc<Mutex<Entries<'static>>>);

#[derive(Default)]
struct Entries<'a> {
    values: HashMap<String, String>,
    bytes: usize,
    reserved: Option<SemaphorePermit<'a>>,
}

impl Store {
    pub fn is_empty(&self) -> bool {
        self.0
            .try_lock()
            .is_ok_and(|entries| entries.values.is_empty())
    }

    // Called only on the blocking JS worker.
    pub(super) fn get(&self, key: String) -> Option<String> {
        self.0.blocking_lock().values.get(&key).cloned()
    }

    pub(super) fn put(&self, key: String, value: String) -> Result<(), &'static str> {
        self.0.blocking_lock().put(&STORE_BUDGET, key, value)
    }

    pub(super) async fn from_json(state: &str) -> Result<Self, String> {
        let mut entries = Entries::default();
        if !state.trim().is_empty() {
            let value: serde_json::Value = serde_json::from_str(state)
                .map_err(|err| format!("invalid script state: {err}"))?;
            let serde_json::Value::Object(values) = value else {
                return Err("script state must be a JSON object".into());
            };
            for (key, value) in values {
                entries
                    .put(&STORE_BUDGET, key, value.to_string())
                    .map_err(|err| err.to_owned())?;
            }
        }
        Ok(Self(Arc::new(Mutex::new(entries))))
    }

    pub(super) async fn to_json(&self) -> Result<String, String> {
        let entries = self.0.lock().await;
        let mut values = serde_json::Map::with_capacity(entries.values.len());
        for (key, value) in &entries.values {
            let value: serde_json::Value = serde_json::from_str(value)
                .map_err(|err| format!("invalid script state value for {key}: {err}"))?;
            values.insert(key.clone(), value);
        }
        serde_json::to_string(&serde_json::Value::Object(values))
            .map_err(|err| format!("failed to serialize script state: {err}"))
    }
}

impl<'a> Entries<'a> {
    fn put(
        &mut self,
        budget: &'a Semaphore,
        key: String,
        value: String,
    ) -> Result<(), &'static str> {
        let previous = self.values.get(&key);
        let count = self.values.len() + usize::from(previous.is_none());
        let bytes = match previous {
            Some(old) => self.bytes - old.len() + value.len(),
            None => self.bytes + key.len() + value.len(),
        };
        if bytes > MAX_STORE || count > 1024 {
            return Err("script store limit exceeded");
        }

        let cost = STORE_COST + bytes + count * ENTRY_COST;
        let held = self
            .reserved
            .as_ref()
            .map_or(0, SemaphorePermit::num_permits);
        if cost > held {
            let extra = budget
                .try_acquire_many((cost - held) as u32)
                .map_err(|_| "process script store limit exceeded")?;
            match &mut self.reserved {
                Some(permit) => permit.merge(extra),
                None => self.reserved = Some(extra),
            }
        } else if let Some(permit) = &mut self.reserved {
            drop(permit.split(held - cost));
        }
        self.values.insert(key, value);
        self.bytes = bytes;
        Ok(())
    }
}

#[test]
fn stores_share_a_budget_without_losing_existing_values() {
    let budget = Semaphore::new(2 * (STORE_COST + ENTRY_COST + 2));
    let mut first = Entries::default();
    let mut second = Entries::default();
    first.put(&budget, "a".into(), "123".into()).unwrap();
    assert!(second.put(&budget, "b".into(), "2".into()).is_err());
    first.put(&budget, "a".into(), "1".into()).unwrap();
    second.put(&budget, "b".into(), "2".into()).unwrap();
    assert_eq!(budget.available_permits(), 0);
    assert!(first.put(&budget, "a".into(), "12".into()).is_err());
    assert_eq!(first.values["a"], "1");
    drop(second);
    first.put(&budget, "a".into(), "12".into()).unwrap();
    drop(first);
    assert_eq!(
        budget.available_permits(),
        2 * (STORE_COST + ENTRY_COST + 2)
    );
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
