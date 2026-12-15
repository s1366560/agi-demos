//! Validate source manifests on the build host. TOML stays out of the guest.
use std::path::PathBuf;

use agistack_plugin_abi::PluginManifestV2;
use proc_macro::TokenStream;
use quote::quote;
use syn::{parse_macro_input, Ident, ItemStruct};

/// Apply to a default-constructible plugin struct. The argument names the native factory.
#[proc_macro_attribute]
pub fn agistack_plugin(attr: TokenStream, item: TokenStream) -> TokenStream {
    let factory = parse_macro_input!(attr as Ident);
    let ty = parse_macro_input!(item as ItemStruct);
    let name = &ty.ident;
    let (id, json) = match load_manifest() {
        Ok(manifest) => manifest,
        Err(reason) => {
            return syn::Error::new_spanned(name, reason)
                .to_compile_error()
                .into()
        }
    };
    quote! {
        #ty
        const _: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../agistack-plugin.toml"));
        impl #name {
            pub const PLUGIN_ID: &'static str = #id;
            pub fn build_manifest() -> ::agistack_plugin_sdk::PluginManifestV2 {
                ::agistack_plugin_sdk::decode_manifest(#json)
            }
        }
        ::agistack_plugin_sdk::export_native!(#name, #factory);
        ::agistack_plugin_sdk::export_guest!(#name);
    }.into()
}

/// For in-host factories whose constructor takes scoped service ports.
#[proc_macro]
pub fn plugin_manifest(input: TokenStream) -> TokenStream {
    parse_macro_input!(input as syn::parse::Nothing);
    let (_, json) = match load_manifest() {
        Ok(manifest) => manifest,
        Err(reason) => return quote!(compile_error!(#reason)).into(),
    };
    quote! {{
        const _: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../agistack-plugin.toml"));
        ::agistack_plugin_sdk::decode_manifest(#json)
    }}.into()
}

fn load_manifest() -> Result<(String, String), String> {
    let dir = PathBuf::from(
        std::env::var_os("CARGO_MANIFEST_DIR").ok_or("missing Cargo manifest directory")?,
    );
    let source = std::fs::read_to_string(dir.join("../agistack-plugin.toml"))
        .map_err(|e| format!("read agistack-plugin.toml: {e}"))?;
    let manifest: PluginManifestV2 =
        toml::from_str(&source).map_err(|e| format!("invalid agistack-plugin.toml: {e}"))?;
    manifest.validate()?;
    let json = serde_json::to_string(&manifest).map_err(|e| e.to_string())?;
    Ok((manifest.id, json))
}
