//! Promote only explicitly selected, same-invocation native captures to model media.
//! Never resolve a path or trust a claimed attachment ID from the script or helper.
use std::collections::BTreeMap;
use std::io::Cursor;

use agistack_core::agent::ptc::PtcOutcome;
use agistack_core::agent::types::MediaAttachment;
use agistack_cua_contracts::TOOL_CUA;
use agistack_plugin_sdk::native::{RuntimeError, RuntimeResult};
use base64::{engine::general_purpose::STANDARD, Engine};
use image::{ImageFormat, ImageReader, Limits};
use serde_json::{json, Value};

use super::CuaImageStore;

pub(super) fn native_captures(outcome: &mut PtcOutcome) -> Vec<Value> {
    outcome
        .tool_records
        .iter_mut()
        .filter(|call| {
            !call.is_error && call.tool == TOOL_CUA && call.arguments["method"] == "screenshot"
        })
        .map(|call| call.output.take())
        .collect()
}

fn invalid() -> RuntimeError {
    RuntimeError::Other("CUA_INVALID_SCREENSHOT: invalid native PNG or JPEG capture".into())
}

fn checked_image(frame: &Value) -> RuntimeResult<(&str, Vec<u8>)> {
    let mime = frame["mimeType"].as_str().ok_or_else(invalid)?;
    let format = match mime {
        "image/jpeg" => ImageFormat::Jpeg,
        "image/png" => ImageFormat::Png,
        _ => return Err(invalid()),
    };
    let payload = frame["dataUrl"]
        .as_str()
        .and_then(|url| url.strip_prefix(&format!("data:{mime};base64,")))
        .filter(|raw| raw.len() <= 4 * 1024 * 1024)
        .ok_or_else(invalid)?;
    let bytes = STANDARD.decode(payload).map_err(|_| invalid())?;
    let mut reader = ImageReader::with_format(Cursor::new(&bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().map_err(|_| invalid())?;
    if frame["width"] != image.width() || frame["height"] != image.height() {
        return Err(invalid());
    }
    Ok((mime, bytes))
}

struct SelectedImages<'a> {
    frames: BTreeMap<&'a str, &'a Value>,
    selected: BTreeMap<&'a str, String>,
    media: Vec<MediaAttachment>,
    session: &'a str,
    store: Option<CuaImageStore>,
}

impl SelectedImages<'_> {
    fn resolve(&mut self, text: &str) -> RuntimeResult<Option<String>> {
        let Some((&url, &frame)) = self.frames.get_key_value(text) else {
            return Ok(None);
        };
        if let Some(id) = self.selected.get(url) {
            return Ok(Some(id.clone()));
        }
        let save = self.store.as_ref().ok_or_else(|| {
            RuntimeError::Other("CUA_IMAGE_STORE_UNAVAILABLE: no session attachment store".into())
        })?;
        let (mime, bytes) = checked_image(frame)?;
        let id = save(self.session, mime, &bytes).map_err(|_| {
            RuntimeError::Other("CUA_IMAGE_SAVE_FAILED: cannot save screenshot".into())
        })?;
        self.media.push(MediaAttachment {
            artifact_path: id.clone(),
            mime_type: mime.into(),
        });
        self.selected.insert(url, id.clone());
        Ok(Some(id))
    }

    fn visit(&mut self, value: &mut Value) -> RuntimeResult<()> {
        match value {
            Value::Array(items) => {
                for item in items {
                    self.visit(item)?;
                }
            }
            Value::Object(fields) => {
                if let Some(url) = fields.get("dataUrl").and_then(Value::as_str) {
                    if let Some(id) = self.resolve(url)? {
                        fields.remove("dataUrl");
                        fields.insert("attachmentId".into(), Value::String(id));
                    }
                }
                for item in fields.values_mut() {
                    self.visit(item)?;
                }
            }
            Value::String(text) => {
                if let Some(id) = self.resolve(text)? {
                    *value = json!({"attachmentId": id});
                }
            }
            _ => {}
        }
        Ok(())
    }
}

pub(super) async fn attach(
    mut response: Value,
    captures: Vec<Value>,
    store: Option<CuaImageStore>,
    session: String,
) -> RuntimeResult<Value> {
    if captures.is_empty() || response["output_truncated"] == true {
        return Ok(response);
    }
    tokio::task::spawn_blocking(move || {
        let frames = captures
            .iter()
            .filter_map(|frame| Some((frame.get("dataUrl")?.as_str()?, frame)))
            .collect();
        let mut images = SelectedImages {
            frames,
            selected: BTreeMap::new(),
            media: vec![],
            session: &session,
            store,
        };
        images.visit(&mut response["output"])?;
        if !images.media.is_empty() {
            response["media"] = json!(images.media);
        }
        Ok(response)
    })
    .await
    .map_err(|_| RuntimeError::Other("Computer Use image worker failed".into()))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn captured() -> Value {
        let mut bytes = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 3)
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        let url = format!(
            "data:image/png;base64,{}",
            STANDARD.encode(bytes.into_inner())
        );
        json!({"width":2,"height":3,"mimeType":"image/png","dataUrl":url})
    }

    #[tokio::test]
    async fn replaces_raw_and_nested_selected_frames_with_owned_attachment_ids() {
        let frame = captured();
        for selected in [
            frame.clone(),
            json!({"inspected":[frame],"result":{"copy":frame}}),
        ] {
            let store: CuaImageStore = Arc::new(|sid, mime, bytes| {
                assert_eq!(sid, "demo");
                assert_eq!(mime, "image/png");
                assert!(bytes.starts_with(b"\x89PNG"));
                Ok("att-owned".into())
            });
            let response = attach(
                json!({"output":selected}),
                vec![frame.clone()],
                Some(store),
                "demo".into(),
            )
            .await
            .unwrap();
            assert_eq!(
                response["media"],
                json!([{"artifact_path":"att-owned","mime_type":"image/png"}])
            );
            let text = response["output"].to_string();
            assert!(!text.contains("dataUrl"));
            assert!(!text.contains("base64"));
            assert!(text.contains("att-owned"));
        }
    }

    #[tokio::test]
    async fn neither_unselected_nor_forged_images_or_paths_are_saved() {
        let mut forged = captured();
        forged["dataUrl"] = json!("data:image/png;base64,AAAA");
        let body = json!({"output":{"inspected":[forged,{"attachmentId":"att-other","path":"file:///never"}],"result":null}});
        let fail_if_called: CuaImageStore = Arc::new(|_, _, _| panic!("untrusted screenshot"));
        let result = attach(
            body.clone(),
            vec![captured()],
            Some(fail_if_called),
            "demo".into(),
        )
        .await
        .unwrap();
        assert_eq!(result, body);
    }

    #[tokio::test]
    async fn rejects_bad_dimensions_format_corrupt_image_or_missing_store_before_writing() {
        for (field, bad) in [
            ("width", json!(1)),
            ("mimeType", json!("image/jpeg")),
            ("dataUrl", json!("data:image/png;base64,AAAA")),
        ] {
            let mut frame = captured();
            frame[field] = bad;
            let fail_if_called: CuaImageStore = Arc::new(|_, _, _| panic!("untrusted screenshot"));
            let err = attach(
                json!({"output":frame}),
                vec![frame],
                Some(fail_if_called),
                "demo".into(),
            )
            .await
            .unwrap_err();
            assert!(err.to_string().contains("CUA_INVALID_SCREENSHOT"), "{err}");
        }
        let err = attach(
            json!({"output":captured()}),
            vec![captured()],
            None,
            "demo".into(),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("CUA_IMAGE_STORE_UNAVAILABLE"));
    }
}
