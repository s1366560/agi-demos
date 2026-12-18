agistack_plugin_sdk::service_adapter!(
    SkillsRulesGuest,
    SkillsRulesGuestFactory,
    "skills-rules",
    crate::policy::dispatch
);
agistack_plugin_sdk::stream_service!(SkillsRulesGuest, "skills-rules");
