agistack_plugin_sdk::service_adapter!(
    PtcWasmGuest,
    PtcWasmGuestFactory,
    "ptc-wasm",
    crate::policy::dispatch
);
agistack_plugin_sdk::stream_service!(PtcWasmGuest, "ptc-wasm");
