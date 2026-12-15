//! Re-read the model's shortlist through the authorized read pipeline.
//! Never feed the unverified shortlist to final acceptance.
use super::*;
use inference::{ACCEPT, CHECK, SELECT};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Focus {
    draft: String,
    targets: Vec<String>,
    checks: Vec<Note>,
}

impl Focus {
    fn next(&self) -> Option<&String> {
        self.targets.get(self.checks.len())
    }

    pub(super) fn verified_names(&self) -> Result<Vec<String>> {
        if self.targets.is_empty() || self.checks.len() != self.targets.len() {
            return Err(UNGROUNDED.into());
        }
        Ok(references(&self.checks))
    }
}

fn name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

// Resolve citations against the inventory. A guessed or ambiguous basename
// is never a read capability. Preserve the model's priority order.
fn resolve(text: &str, paths: &[String], allowed: &[String]) -> Vec<String> {
    let mut counts = BTreeMap::new();
    for p in paths {
        *counts.entry(name(p)).or_insert(0_usize) += 1;
    }
    let mut selected = paths
        .iter()
        .filter_map(|path| {
            let file = name(path);
            if !allowed.iter().any(|v| v == file) {
                return None;
            }
            let pos = text
                .find(path.as_str())
                .or_else(|| (counts[file] == 1).then(|| text.find(file)).flatten())?;
            Some((pos, path))
        })
        .collect::<Vec<_>>();
    selected.sort();
    selected
        .into_iter()
        .take(8)
        .map(|(_, p)| p.clone())
        .collect()
}

impl Runtime {
    pub(super) async fn recheck(
        &self,
        c: &Caller,
        j: &Job,
        p: &Plan,
        m: &MeteringBinding,
        paths: &[String],
    ) -> Result<Step> {
        let Some(focus) = &p.focus else {
            let request = inference::prompt(j, m, SELECT, &dispatch::report(p))?;
            self.start_inference(c, j, 1).await?;
            let allowed = references(&p.notes);
            let verdict = self.verdict(c, j, request, allowed.clone()).await?;
            let targets = resolve(&review(&verdict)?, paths, &allowed);
            if targets.is_empty() {
                return Err(UNGROUNDED.into());
            }
            return Ok(Step::Select { verdict, targets });
        };
        let Some(path) = focus.next() else {
            let names = focus.verified_names()?;
            let body = json!({"files":p.cursor.file,"lines":p.lines,"all_source_ranges_reviewed":p.complete(),
                "independent_checks":focus.checks.iter().map(|n|&n.text).collect::<Vec<_>>()});
            let request = inference::prompt(j, m, ACCEPT, &body.to_string())?;
            self.start_inference(c, j, 1).await?;
            return Ok(Step::Accept(self.verdict(c, j, request, names).await?));
        };
        if paths.binary_search(path).is_err() {
            return Err(UNGROUNDED.into());
        }
        let source = self.read_source(c, j, path, &p.read).await?;
        let lines = source.body.lines().collect::<Vec<_>>();
        let mut edge = lines.len().div_ceil(2);
        let request = loop {
            let first = edge.min(lines.len());
            let last = lines.len().saturating_sub(edge).max(first);
            let mut body = json!({"draft":focus.draft,"target":path,"line_count":source.lines,
                "full_file":first==last,"omitted_lines":last-first})
            .to_string();
            for (i, line) in lines.iter().enumerate() {
                if i == first && first != last {
                    body.push_str("\n[... middle omitted in recheck ...]");
                }
                if i < first || i >= last {
                    use std::fmt::Write;
                    write!(body, "\n{}: {}", i + 1, line).unwrap();
                }
            }
            match inference::prompt(j, m, CHECK, &body) {
                Ok(request) => break request,
                Err(e) if e == metering::OVERFLOW && edge > 1 => edge /= 2,
                Err(e) => return Err(e),
            }
        };
        self.start_inference(c, j, 1).await?;
        let verdict = self
            .verdict(c, j, request, vec![name(path).to_owned()])
            .await?;
        Ok(Step::Check {
            path: path.clone(),
            version: source.version,
            calls: source.calls,
            entire: edge * 2 >= lines.len(),
            verdict,
        })
    }
}

pub(super) fn select(
    j: &mut Job,
    p: &mut Plan,
    verdict: Verdict,
    targets: Vec<String>,
) -> Result<()> {
    if p.focus.is_some() || targets.is_empty() || targets.len() > 8 {
        return Err(UNGROUNDED.into());
    }
    let draft = review(&verdict)?;
    record(j, SELECT, &verdict);
    p.focus = Some(Focus {
        draft,
        targets,
        checks: vec![],
    });
    Ok(())
}

pub(super) fn checked(
    j: &mut Job,
    p: &mut Plan,
    verdict: Verdict,
    path: String,
    version: String,
    calls: Vec<String>,
    entire: bool,
) -> Result<()> {
    let f = p.focus.as_mut().ok_or(UNGROUNDED)?;
    if f.next() != Some(&path) || version.is_empty() || calls.is_empty() {
        return Err(UNGROUNDED.into());
    }
    let text = review(&verdict)?;
    let citations = matched(&text, &[name(&path).to_owned()])?;
    record(j, CHECK, &verdict);
    j.audit.push(json!({"action":"source_recheck","path":path,"version":version,"calls":calls,"entire":entire,"at":now()}));
    f.checks.push(Note {
        level: 0,
        text,
        citations,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selections_must_resolve_to_cited_files_in_priority_order() {
        let paths = vec![
            "a/lib.rs".into(),
            "b/lib.rs".into(),
            "c/main.rs".into(),
            "d/other.rs".into(),
        ];
        let allowed = vec!["lib.rs".into(), "main.rs".into()];
        assert_eq!(
            resolve("lib.rs, main.rs, b/lib.rs, d/other.rs", &paths, &allowed),
            ["c/main.rs", "b/lib.rs"]
        );
        assert!(resolve("lib.rs", &paths, &allowed).is_empty());
    }
}
