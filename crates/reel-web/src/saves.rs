//! Per-game localStorage records, using the same bounded binary format as native saves.
use reel_core::{budget::QueueLimits, wake::WakeSignal};
use reel_engine::aside::{checkpoint::CheckpointRecord, data::DataDocument, saves::SaveSlot};
use reel_player::saves::{RuntimeSaves, SaveCodec, SaveService, SaveStorage, StorageError};
use std::{io::Cursor, sync::Arc};
use wasm_bindgen::JsValue;
use web_sys::{Storage, Window};

pub(super) fn runtime(key: String, max_bytes: u64) -> RuntimeSaves {
    // Length-prefix the game identity so separators in either a game key or slot
    // name cannot create a key belonging to another game on the same origin.
    let storage = BrowserSaves {
        prefix: format!("reel/v1/{}/{key}/", key.len()),
        codec: SaveCodec::new(max_bytes),
    };
    let service = SaveService::new(
        Arc::new(storage),
        QueueLimits {
            max_requests: 1,
            max_bytes,
        },
        WakeSignal::new(|| {}),
    );
    RuntimeSaves::new(service, max_bytes)
}

// Keep only portable data on the worker. Acquire the browser storage handle
// inside each request so storage denial reaches the script as an IO error.
struct BrowserSaves {
    prefix: String,
    codec: SaveCodec,
}

fn storage_error(error: JsValue) -> StorageError {
    format!("Browser storage failed: {error:?}").into()
}

fn window() -> Result<Window, StorageError> {
    web_sys::window().ok_or_else(|| "Browser window is unavailable".into())
}

fn storage() -> Result<Storage, StorageError> {
    window()?
        .local_storage()
        .map_err(storage_error)?
        .ok_or_else(|| "Browser storage is unavailable".into())
}

fn record(key: &str) -> Result<Option<Vec<u8>>, StorageError> {
    let Some(encoded) = storage()?.get_item(key).map_err(storage_error)? else {
        return Ok(None);
    };
    let binary = window()?.atob(&encoded).map_err(storage_error)?;
    Ok(Some(binary.chars().map(|c| c as u8).collect()))
}

fn publish(key: &str, bytes: Vec<u8>) -> Result<(), StorageError> {
    // btoa interprets each Latin-1 code point as one byte. Publish only once,
    // after encoding succeeds, so a quota error leaves the old value intact.
    let binary: String = bytes.into_iter().map(char::from).collect();
    let encoded = window()?.btoa(&binary).map_err(storage_error)?;
    storage()?.set_item(key, &encoded).map_err(storage_error)
}

impl BrowserSaves {
    fn slot_key(&self, slot: &str) -> String {
        format!("{}slot/{slot}", self.prefix)
    }

    fn data_key(&self, key: &str) -> String {
        format!("{}data/{key}", self.prefix)
    }

    fn slot(&self, slot: &str) -> Result<Cursor<Vec<u8>>, StorageError> {
        let bytes = record(&self.slot_key(slot))?.ok_or("Save slot not found")?;
        Ok(Cursor::new(bytes))
    }
}

impl SaveStorage for BrowserSaves {
    fn write(
        &self,
        slot: SaveSlot,
        checkpoint: &CheckpointRecord,
        thumbnail: Option<&[u8]>,
    ) -> Result<(), StorageError> {
        let mut bytes = Vec::new();
        self.codec.write(&mut bytes, &slot, checkpoint, thumbnail)?;
        publish(&self.slot_key(&slot.id), bytes)
    }

    fn read(&self, slot: &str) -> Result<CheckpointRecord, StorageError> {
        self.codec.read(&mut self.slot(slot)?, slot)
    }

    fn thumbnail(&self, slot: &str) -> Result<Option<Vec<u8>>, StorageError> {
        self.codec.thumbnail(&mut self.slot(slot)?, slot)
    }

    fn copy(&self, source: &str, destination: &str) -> Result<(), StorageError> {
        let mut bytes = Vec::new();
        self.codec
            .copy(&mut self.slot(source)?, &mut bytes, source, destination)?;
        if source != destination {
            publish(&self.slot_key(destination), bytes)?;
        }
        Ok(())
    }

    fn delete(&self, slot: &str) -> Result<(), StorageError> {
        storage()?
            .remove_item(&self.slot_key(slot))
            .map_err(storage_error)
    }

    fn list(&self) -> Result<Vec<SaveSlot>, StorageError> {
        let storage = storage()?;
        let prefix = self.slot_key("");
        let mut slots = Vec::new();
        for i in 0..storage.length().map_err(storage_error)? {
            if let Some(key) = storage.key(i).map_err(storage_error)?
                && let Some(id) = key.strip_prefix(&prefix)
                && let Some(bytes) = record(&key)?
            {
                let slot = self.codec.slot(&mut Cursor::new(bytes))?;
                if slot.id != id {
                    return Err("slot identity mismatch".into());
                }
                slots.push(slot);
            }
        }
        slots.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(slots)
    }

    fn write_data(&self, key: &str, data: &DataDocument) -> Result<(), StorageError> {
        let mut bytes = Vec::new();
        self.codec.write_data(&mut bytes, data)?;
        publish(&self.data_key(key), bytes)
    }

    fn read_data(&self, key: &str) -> Result<Option<DataDocument>, StorageError> {
        record(&self.data_key(key))?
            .map(|bytes| self.codec.read_data(&mut bytes.as_slice()))
            .transpose()
    }

    fn delete_data(&self, key: &str) -> Result<(), StorageError> {
        storage()?
            .remove_item(&self.data_key(key))
            .map_err(storage_error)
    }
}
