//! Preflight for signed, parallel ES modules. Parse without executing package
//! code. Relative imports must stay inside this artifact's public file tree.
use std::collections::BTreeSet;

use agistack_runtime::manifest::{canonical_ui_path, SHARED_CLIENT_MODULES};
use tree_sitter::{Node, Parser};

pub(super) fn check(
    path: &str,
    bytes: &[u8],
    files: &BTreeSet<String>,
    external: &[String],
) -> Result<(), String> {
    let source = std::str::from_utf8(bytes).map_err(|_| format!("invalid UTF-8 in {path}"))?;
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_javascript::LANGUAGE.into())
        .map_err(|e| e.to_string())?;
    let tree = parser
        .parse(bytes, None)
        .filter(|tree| !tree.root_node().has_error())
        .ok_or_else(|| format!("invalid JavaScript module: {path}"))?;
    let mut cursor = tree.walk();
    loop {
        let node = cursor.node();
        if let Some(spec) = specifier(node)? {
            let value = &source[spec.byte_range()];
            if !matches!(spec.kind(), "string" | "template_string")
                || value.contains('\\')
                || value.contains("${")
                || value.len() < 3
            {
                return Err(format!("import requires a literal specifier in {path}"));
            }
            let name = &value[1..value.len() - 1];
            if !resolves(path, name, files, external) {
                return Err(format!("unresolved module import in {path}"));
            }
        }
        if !cursor.goto_first_child() {
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    return Ok(());
                }
            }
        }
    }
}

fn specifier(node: Node<'_>) -> Result<Option<Node<'_>>, String> {
    match node.kind() {
        "import_statement" | "export_statement" => Ok(node.child_by_field_name("source")),
        "call_expression"
            if node
                .child_by_field_name("function")
                .is_some_and(|f| f.kind() == "import") =>
        {
            let args = node
                .child_by_field_name("arguments")
                .ok_or("invalid import")?;
            let mut cursor = args.walk();
            let first = args.named_children(&mut cursor).find(|n| !n.is_extra());
            first.map(Some).ok_or_else(|| "empty import".to_string())
        }
        _ => Ok(None),
    }
}

fn resolves(path: &str, name: &str, files: &BTreeSet<String>, external: &[String]) -> bool {
    if !name.starts_with("./") && !name.starts_with("../") {
        return SHARED_CLIENT_MODULES.contains(&name) || external.iter().any(|e| e == name);
    }
    let mut parts: Vec<_> = path.split('/').collect();
    parts.pop();
    for part in name.split('/') {
        match part {
            "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return false;
                }
            }
            part => parts.push(part),
        }
    }
    let target = parts.join("/");
    canonical_ui_path(&target)
        && (target.ends_with(".mjs") || target.ends_with(".js"))
        && files.contains(&target)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_resolve_lexically_without_executing_javascript() {
        let files = BTreeSet::from(["ui/part.js".to_owned()]);
        let validate = |source: &str| {
            check(
                "ui/pkg/main.mjs",
                source.as_bytes(),
                &files,
                &["ext.lib".into()],
            )
        };
        validate(
            r#"
          // import('./missing.js')
          const expr = "import('ignored')";
          import React from 'react';
          export {hello} from 'ext.lib';
          export * from '../part.js';
          const load = () => import(/* lazy */ '../part.js');
          throw new Error("do not execute");
        "#,
        )
        .unwrap();
        for source in [
            "import(url)",
            "import('./lost.js')",
            "import(`./${name}.js`)",
            "export * from '../../../ui/part.js'",
            "import 'ext.unbound'",
            "import('https://example.invalid/app.js')",
            "export const a =;",
        ] {
            assert!(validate(source).is_err(), "{source}");
        }
    }
}
