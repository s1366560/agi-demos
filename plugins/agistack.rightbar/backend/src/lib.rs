//! Responsive guide layout. No access to sessions or workspace contents.
use agistack_plugin_sdk::{
    agistack_plugin, async_trait, AgiStackPlugin, GuestHostApi, PluginError, PluginHttpRequest,
    PluginHttpResponse, PluginManifestV2,
};

#[agistack_plugin(RightbarFactory)]
#[derive(Default)]
pub struct Rightbar;

#[cfg_attr(feature = "in-host", async_trait)]
#[cfg_attr(not(feature = "in-host"), async_trait(?Send))]
impl AgiStackPlugin for Rightbar {
    fn manifest() -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&mut self, _: &GuestHostApi) -> Result<(), PluginError> {
        Ok(())
    }

    async fn handle_route(
        &self,
        req: PluginHttpRequest,
        _: &GuestHostApi,
    ) -> Result<PluginHttpResponse, PluginError> {
        if req.method != "GET" || req.relative_path != "/layout" {
            return Ok(PluginHttpResponse::not_found());
        }
        let width = req.query.get("width").and_then(|s| s.parse::<u32>().ok());
        Ok(PluginHttpResponse {
            status: if width.is_some() { 200 } else { 400 },
            headers: [("content-type".into(), "application/json".into())].into(),
            body: width
                .map_or_else(|| "null".into(), |w| columns(w).to_string())
                .into_bytes(),
        })
    }
}

fn columns(width: u32) -> u32 {
    (width / 256).clamp(1, 3)
}

#[test]
fn guide_respects_card_width_and_column_limit() {
    assert_eq!(
        [0, 511, 512, 767, 768, u32::MAX].map(columns),
        [1, 1, 2, 2, 3, 3]
    );
}
