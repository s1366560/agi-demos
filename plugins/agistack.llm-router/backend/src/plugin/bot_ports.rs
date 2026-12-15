use agistack_bot_contracts::ports::{authorize, enabled, error, text, GENERATE, LLM_GRANT, MODELS};
mod inference;
mod model_options;
pub(crate) use inference::register_model;
