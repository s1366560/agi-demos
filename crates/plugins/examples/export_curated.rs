//! Materialize the official curated portable plugins into Schema 2.1-ready
//! directories (with `backend/index.js` layout) for `.agipkg` packaging.

use std::path::Path;

fn export_entry(entry: &agistack_plugins::CuratedPluginEntry, dest: &Path) {
    agistack_plugins::builtin_catalog::materialize_curated_plugin(entry, dest)
        .expect("materialize curated plugin");
    let root_entry = dest.join("index.js");
    if root_entry.is_file() {
        let backend_dir = dest.join("backend");
        std::fs::create_dir_all(&backend_dir).expect("create backend dir");
        std::fs::rename(&root_entry, backend_dir.join("index.js")).expect("move index.js");
        let manifest_path = dest.join("agistack-plugin.json");
        let raw = std::fs::read_to_string(&manifest_path).expect("read manifest");
        let mut doc: serde_json::Value = serde_json::from_str(&raw).expect("parse manifest");
        doc["runtime"]["entry"] = serde_json::Value::String("backend/index.js".into());
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&doc).expect("encode manifest"),
        )
        .expect("write manifest");
    }
    println!("Exported {}@{}", entry.id, entry.version);
}

fn main() {
    let out = std::env::args()
        .nth(1)
        .expect("usage: export_curated <out-dir>");
    let root = Path::new(&out);
    for entry in agistack_plugins::official_curated_plugins() {
        let dir = root.join(format!("{}@{}", entry.id, entry.version));
        export_entry(&entry, &dir);

        if entry.version == "2.0.0" {
            let mut patch = entry.clone();
            patch.version = "2.0.1".into();
            patch.manifest_json["version"] = serde_json::Value::String("2.0.1".into());
            let patch_dir = root.join(format!("{}@2.0.1", patch.id));
            export_entry(&patch, &patch_dir);
        }
    }
}
