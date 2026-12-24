agistack_plugin_sdk::service_adapter!(
    OpenskyGuest,
    OpenskyGuestFactory,
    "opensky",
    crate::policy::dispatch
);
agistack_plugin_sdk::stream_service!(OpenskyGuest, "opensky");
