//! Epoch-guarded physical input execution, `WindowOnly` lock enforcement, and
//! clipboard-preserving paste helpers for [`DesktopControlPort`].

use std::sync::Arc;

use agistack_runtime::{DesktopInputRequest, DesktopInputResponse, DesktopLeaseScope};
use serde_json::json;

use crate::clipboard::{paste_preserving_clipboard, ClipboardRestoreOutcome};
use crate::driver::{
    with_borrowed_cursor_threshold, CursorBorrowResult, CursorPoint, DesktopNativeDriver,
    DriverClipboardAdapter,
};
use crate::port::DesktopControlPort;

const TYPE_TEXT_CHUNK_CHARS: usize = 16;

impl DesktopControlPort {
    /// Clipboard-preserving paste under the shared physical input mutex with
    /// pre-lock and in-flight `DesktopEpoch` watching, `WindowOnly` enforcement,
    /// and unconditional modifier cleanup.
    pub async fn clipboard_paste(
        &self,
        scope: &DesktopLeaseScope,
        text: &str,
    ) -> Result<ClipboardRestoreOutcome, String> {
        self.arbiter.register_lease(scope);
        let driver = Arc::clone(&self.driver);
        let driver_release = Arc::clone(&self.driver);
        let text_owned = text.to_string();
        let paste_keys = if self.driver.platform() == "macos" {
            vec!["Command".to_string(), "v".to_string()]
        } else {
            vec!["Control".to_string(), "v".to_string()]
        };

        let (outcome, _epoch) = self
            .arbiter
            .run_with_epoch_guard(
                move |_epoch| {
                    let drv = Arc::clone(&driver);
                    async move {
                        enforce_window_lock_on_driver(drv.as_ref()).await?;
                        let backend = Arc::new(DriverClipboardAdapter::new(Arc::clone(&drv)));
                        let drv_paste = Arc::clone(&drv);
                        let (_, outcome) =
                            paste_preserving_clipboard(backend, &text_owned, || async move {
                                drv_paste.key_combo(&paste_keys).await
                            })
                            .await?;
                        Ok(outcome)
                    }
                },
                move || async move {
                    let _ = driver_release.release_all_modifiers().await;
                },
            )
            .await?;
        Ok(outcome)
    }

    pub(crate) async fn execute_input_call(
        &self,
        scope: DesktopLeaseScope,
        request: DesktopInputRequest,
    ) -> DesktopInputResponse {
        self.arbiter.register_lease(&scope);

        if matches!(request, DesktopInputRequest::ReleaseAll) {
            let _guard = self.arbiter.lock_physical_input().await;
            return match self.driver.release_all_modifiers().await {
                Ok(()) => DesktopInputResponse::ok(json!({ "released": true })),
                Err(err) => DesktopInputResponse::err(err),
            };
        }

        if let Some(err) = validate_input_coordinates(&request) {
            return DesktopInputResponse::err(err);
        }

        if let DesktopInputRequest::TypeText { text } = request {
            return self.execute_type_text(&text).await;
        }

        let driver = Arc::clone(&self.driver);
        let driver_release = Arc::clone(&self.driver);

        match request {
            DesktopInputRequest::Move { x, y } => {
                match self
                    .arbiter
                    .run_with_epoch_guard(
                        move |_epoch| {
                            let drv = Arc::clone(&driver);
                            async move {
                                enforce_window_lock_on_driver(drv.as_ref()).await?;
                                drv.mouse_move(x, y).await
                            }
                        },
                        move || async move {
                            let _ = driver_release.release_all_modifiers().await;
                        },
                    )
                    .await
                {
                    Ok(((), epoch)) => {
                        DesktopInputResponse::ok(json!({ "x": x, "y": y, "epoch": epoch }))
                    }
                    Err(err) => DesktopInputResponse::err(err),
                }
            }
            DesktopInputRequest::Click {
                x,
                y,
                button,
                clicks,
                modifiers,
                takeover_threshold_px,
            } => {
                match self
                    .arbiter
                    .run_with_epoch_guard_and_post(
                        move |_epoch| {
                            let drv = Arc::clone(&driver);
                            async move {
                                enforce_window_lock_on_driver(drv.as_ref()).await?;
                                // Release held modifiers BEFORE with_borrowed_cursor restores the
                                // pointer, and use mouse_click_in_place to avoid redundant mouse_move.
                                let ((), borrow) = with_borrowed_cursor_threshold(
                                    drv.as_ref(),
                                    CursorPoint { x, y },
                                    takeover_threshold_px,
                                    || {
                                        let drv_click = Arc::clone(&drv);
                                        let mods = modifiers.clone();
                                        async move {
                                            let res = drv_click
                                                .mouse_click_in_place(button, clicks, &mods)
                                                .await;
                                            let _ = drv_click.release_all_modifiers().await;
                                            res
                                        }
                                    },
                                )
                                .await?;
                                Ok(borrow)
                            }
                        },
                        move || async move {
                            let _ = driver_release.release_all_modifiers().await;
                        },
                        |borrow, epoch| self.format_borrow_response(borrow, epoch),
                    )
                    .await
                {
                    Ok(resp) => resp,
                    Err(err) => DesktopInputResponse::err(err),
                }
            }
            DesktopInputRequest::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                button,
                duration_ms,
            } => {
                match self
                    .arbiter
                    .run_with_epoch_guard(
                        move |_epoch| {
                            let drv = Arc::clone(&driver);
                            async move {
                                enforce_window_lock_on_driver(drv.as_ref()).await?;
                                drv.mouse_drag(from_x, from_y, to_x, to_y, button, duration_ms)
                                    .await
                            }
                        },
                        move || async move {
                            let _ = driver_release.release_all_modifiers().await;
                        },
                    )
                    .await
                {
                    Ok(((), epoch)) => DesktopInputResponse::ok(json!({ "epoch": epoch })),
                    Err(err) => DesktopInputResponse::err(err),
                }
            }
            DesktopInputRequest::Scroll {
                x,
                y,
                delta_x,
                delta_y,
                takeover_threshold_px,
            } => {
                if !driver.supports_cursor_borrow() {
                    match self
                        .arbiter
                        .run_with_epoch_guard(
                            move |_epoch| {
                                let drv = Arc::clone(&driver);
                                async move {
                                    enforce_window_lock_on_driver(drv.as_ref()).await?;
                                    drv.mouse_scroll(x, y, delta_x, delta_y).await
                                }
                            },
                            move || async move {
                                let _ = driver_release.release_all_modifiers().await;
                            },
                        )
                        .await
                    {
                        Ok(((), epoch)) => DesktopInputResponse::ok(
                            json!({ "local_scroll": true, "epoch": epoch }),
                        ),
                        Err(err) => DesktopInputResponse::err(err),
                    }
                } else {
                    match self
                        .arbiter
                        .run_with_epoch_guard_and_post(
                            move |_epoch| {
                                let drv = Arc::clone(&driver);
                                async move {
                                    enforce_window_lock_on_driver(drv.as_ref()).await?;
                                    let ((), borrow) = with_borrowed_cursor_threshold(
                                        drv.as_ref(),
                                        CursorPoint { x, y },
                                        takeover_threshold_px,
                                        || {
                                            let drv_scroll = Arc::clone(&drv);
                                            async move {
                                                drv_scroll
                                                    .mouse_scroll_in_place(delta_x, delta_y)
                                                    .await
                                            }
                                        },
                                    )
                                    .await?;
                                    Ok(borrow)
                                }
                            },
                            move || async move {
                                let _ = driver_release.release_all_modifiers().await;
                            },
                            |borrow, epoch| self.format_borrow_response(borrow, epoch),
                        )
                        .await
                    {
                        Ok(resp) => resp,
                        Err(err) => DesktopInputResponse::err(err),
                    }
                }
            }
            DesktopInputRequest::KeyPress { key, modifiers } => {
                match self
                    .arbiter
                    .run_with_epoch_guard(
                        move |_epoch| {
                            let drv = Arc::clone(&driver);
                            async move {
                                enforce_window_lock_on_driver(drv.as_ref()).await?;
                                drv.key_press(&key, &modifiers).await
                            }
                        },
                        move || async move {
                            let _ = driver_release.release_all_modifiers().await;
                        },
                    )
                    .await
                {
                    Ok(((), epoch)) => DesktopInputResponse::ok(json!({ "epoch": epoch })),
                    Err(err) => DesktopInputResponse::err(err),
                }
            }
            DesktopInputRequest::KeyCombo { keys } => {
                match self
                    .arbiter
                    .run_with_epoch_guard(
                        move |_epoch| {
                            let drv = Arc::clone(&driver);
                            async move {
                                enforce_window_lock_on_driver(drv.as_ref()).await?;
                                drv.key_combo(&keys).await
                            }
                        },
                        move || async move {
                            let _ = driver_release.release_all_modifiers().await;
                        },
                    )
                    .await
                {
                    Ok(((), epoch)) => DesktopInputResponse::ok(json!({ "epoch": epoch })),
                    Err(err) => DesktopInputResponse::err(err),
                }
            }
            DesktopInputRequest::TypeText { .. } | DesktopInputRequest::ReleaseAll => {
                unreachable!("handled above")
            }
        }
    }

    async fn execute_type_text(&self, text: &str) -> DesktopInputResponse {
        let chunks: Vec<String> = if text.is_empty() {
            vec![String::new()]
        } else {
            text.chars()
                .collect::<Vec<_>>()
                .chunks(TYPE_TEXT_CHUNK_CHARS)
                .map(|slice| slice.iter().collect())
                .collect()
        };
        let driver_chunk = Arc::clone(&self.driver);
        let driver_release = Arc::clone(&self.driver);
        match self
            .arbiter
            .run_chunked_with_epoch_guard(
                &chunks,
                move |chunk| {
                    let drv = Arc::clone(&driver_chunk);
                    let chunk_text = chunk.clone();
                    async move {
                        enforce_window_lock_on_driver(drv.as_ref()).await?;
                        if !chunk_text.is_empty() {
                            drv.type_text(&chunk_text).await?;
                        }
                        Ok(())
                    }
                },
                move || async move {
                    let _ = driver_release.release_all_modifiers().await;
                },
            )
            .await
        {
            Ok(written_chunks) => DesktopInputResponse::ok(json!({
                "chunks": if text.is_empty() { 0 } else { written_chunks },
                "epoch": self.arbiter.current_epoch(),
            })),
            Err(err) => DesktopInputResponse::err(err),
        }
    }

    fn format_borrow_response(
        &self,
        borrow: CursorBorrowResult,
        epoch_before: u64,
    ) -> DesktopInputResponse {
        if borrow.human_takeover {
            let new_epoch = self.arbiter.bump_epoch();
            DesktopInputResponse {
                ok: false,
                data: json!({
                    "human_takeover": true,
                    "human_delta": borrow.human_delta,
                    "restored_to": borrow.restored_to,
                    "epoch": new_epoch,
                }),
                error: Some("human_takeover".into()),
            }
        } else {
            DesktopInputResponse::ok(json!({
                "human_takeover": false,
                "human_delta": borrow.human_delta,
                "restored_to": borrow.restored_to,
                "epoch": epoch_before,
            }))
        }
    }
}

async fn enforce_window_lock_on_driver(driver: &dyn DesktopNativeDriver) -> Result<(), String> {
    let lock = driver.window_lock_state().await?;
    let Some(locked_id) = lock.locked_window_id else {
        return Ok(());
    };
    let fg = driver.foreground_identity().await?;
    if fg.window_id != locked_id {
        return Err(format!(
            "window_lock_violation: foreground window '{}' does not match locked window '{locked_id}'",
            fg.window_id
        ));
    }
    Ok(())
}

fn validate_input_coordinates(request: &DesktopInputRequest) -> Option<&'static str> {
    let invalid = match request {
        DesktopInputRequest::Move { x, y } => !x.is_finite() || !y.is_finite(),
        DesktopInputRequest::Click {
            x,
            y,
            takeover_threshold_px,
            ..
        } => {
            !x.is_finite()
                || !y.is_finite()
                || takeover_threshold_px.is_some_and(|t| !t.is_finite() || t <= 0.0)
        }
        DesktopInputRequest::Drag {
            from_x,
            from_y,
            to_x,
            to_y,
            ..
        } => !from_x.is_finite() || !from_y.is_finite() || !to_x.is_finite() || !to_y.is_finite(),
        DesktopInputRequest::Scroll {
            x,
            y,
            delta_x,
            delta_y,
            takeover_threshold_px,
        } => {
            !x.is_finite()
                || !y.is_finite()
                || !delta_x.is_finite()
                || !delta_y.is_finite()
                || takeover_threshold_px.is_some_and(|t| !t.is_finite() || t <= 0.0)
        }
        _ => false,
    };
    invalid.then_some("desktop input coordinates and deltas must be finite")
}
