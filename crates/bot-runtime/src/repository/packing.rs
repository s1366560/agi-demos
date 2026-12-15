//! Consecutive full lines, independently metered for each inference.
use super::*;
use std::fmt::Write;

pub(super) struct Packet {
    pub rows: std::ops::Range<usize>,
    pub body: String,
    pub proof: Vec<Value>,
    pub end: Cursor,
}

struct Row {
    file: usize,
    line: u32,
    start: usize,
    end: usize,
    cumulative: usize,
}

fn index(sources: &[reading::Source], skip: u32) -> Result<Vec<Row>> {
    let mut rows = Vec::new();
    let mut cumulative = 0;
    for (file, source) in sources.iter().enumerate() {
        let seen = if file == 0 { skip } else { 0 };
        if seen > source.lines || (seen != 0 && seen == source.lines) {
            return Err("Invalid review cursor for source".into());
        }
        // Estimate only for the first probe. Headers and complete raw text
        // are always counted together by the meter before emission.
        cumulative += source.path.len() + 32;
        if source.body.is_empty() && source.lines == 0 {
            rows.push(Row {
                file,
                line: 0,
                start: 0,
                end: 0,
                cumulative,
            });
            continue;
        }
        let mut start = 0;
        let mut line = 0;
        for chunk in source.body.split_inclusive('\n') {
            let end = start + chunk.len();
            line += 1;
            if line > seen {
                cumulative += chunk.len();
                rows.push(Row {
                    file,
                    line,
                    start,
                    end,
                    cumulative,
                });
            }
            start = end;
        }
        if line != source.lines {
            return Err("Source line count differs from the read evidence".into());
        }
    }
    Ok(rows)
}

fn spans(rows: &[Row]) -> impl Iterator<Item = (&Row, &Row)> {
    rows.chunk_by(|a, b| a.file == b.file)
        .map(|group| (&group[0], &group[group.len() - 1]))
}

fn render(rows: &[Row], sources: &[reading::Source]) -> String {
    let mut body = String::new();
    for (first, last) in spans(rows) {
        let source = &sources[first.file];
        if !body.is_empty() && !body.ends_with('\n') {
            body.push('\n');
        }
        writeln!(
            body,
            "--- {} | lines {}..{} of {} | {} ---",
            source.path,
            first.line.max(1),
            last.line,
            source.lines,
            if first.line <= 1 && last.line == source.lines {
                "whole file"
            } else {
                "excerpt, NOT the whole file"
            }
        )
        .expect("writing to a string");
        body.push_str(&source.body[first.start..last.end]);
    }
    body
}

fn fit(
    rows: &[Row],
    base: usize,
    sources: &[reading::Source],
    meter: &metering::Meter,
    budget: usize,
) -> Result<(usize, String)> {
    let estimate = |bytes| rows.partition_point(|row| row.cumulative - base <= bytes);
    let mut n = estimate(budget.saturating_mul(22) / 10).max(1);
    let mut high = rows.len() + 1;
    let mut low = 0;
    let mut best = String::new();
    let mut probes = 0;
    loop {
        let body = render(&rows[..n], sources);
        let cost = meter.count(&body);
        probes += 1;
        if cost <= budget {
            low = n;
            best = body;
            if n == rows.len() || budget - cost <= budget / 40 {
                break;
            }
        } else if n == 1 {
            return Err(format!(
                "Review window cannot fit one complete line of {} at line {}",
                sources[rows[0].file].path,
                rows[0].line.max(1)
            ));
        } else {
            high = n;
        }
        if high == low + 1 || (probes >= 6 && low > 0) {
            break;
        }
        // Use the observed byte/token ratio, then bisect for mixed-density
        // files. Never assume BPE counts are additive across row boundaries.
        let bytes = rows[n - 1].cumulative - base;
        n = if probes <= 3 {
            estimate(bytes.saturating_mul(budget) / cost.max(1)).clamp(low + 1, high - 1)
        } else {
            low + (high - low) / 2
        };
    }
    Ok((low, best))
}

pub(super) fn pack(
    start: &Cursor,
    sources: &[reading::Source],
    meter: &metering::Meter,
    budget: usize,
    max_packets: usize,
) -> Result<Vec<Packet>> {
    if max_packets == 0 {
        return Ok(Vec::new());
    }
    let index = index(sources, start.line)?;
    let mut rows = index.as_slice();
    let mut base = 0;
    let mut packets = Vec::new();
    while !rows.is_empty() && packets.len() < max_packets {
        let (count, body) = fit(rows, base, sources, meter, budget)?;
        let (selected, remaining) = rows.split_at(count);
        let offset = index.len() - rows.len();
        packets.push(packet(
            start,
            sources,
            selected,
            body,
            offset..offset + count,
        )?);
        let last = &selected[count - 1];
        base = last.cumulative;
        rows = remaining;
    }
    Ok(packets)
}

fn packet(
    start: &Cursor,
    sources: &[reading::Source],
    selected: &[Row],
    body: String,
    rows: std::ops::Range<usize>,
) -> Result<Packet> {
    let proof = spans(selected)
        .map(|(first, last)| {
            let src = &sources[first.file];
            json!({"path":src.path,"version":src.version,"from":first.line.max(1),
                "through":last.line,"total":src.lines,"calls":src.calls})
        })
        .collect();
    let last = selected.last().ok_or("Empty source range")?;
    let done = last.line == sources[last.file].lines;
    let end = Cursor {
        file: start
            .file
            .checked_add(last.file + usize::from(done))
            .ok_or("Review cursor overflow")?,
        line: if done { 0 } else { last.line },
    };

    Ok(Packet {
        rows,
        proof,
        body,
        end,
    })
}

// Subdivide only the rejected packet using host row boundaries. Never
// interpret source text as a header or ask a model to pick the next offset.
pub(super) fn halves(
    start: &Cursor,
    sources: &[reading::Source],
    packet_rows: std::ops::Range<usize>,
) -> Result<[Packet; 2]> {
    let rows = index(sources, start.line)?;
    let mid = packet_rows.start + packet_rows.len() / 2;
    let part = |span: std::ops::Range<usize>| {
        let selected = rows.get(span.clone()).ok_or("Invalid source span")?;
        packet(start, sources, selected, render(selected, sources), span)
    };
    Ok([part(packet_rows.start..mid)?, part(mid..packet_rows.end)?])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(path: &str, body: String) -> reading::Source {
        let mut src = reading::Source::new(path);
        src.lines = body.lines().count().try_into().unwrap();
        src.body = body;
        src.version = "version".into();
        src.calls.push("call".into());
        src
    }

    #[test]
    fn partition_preserves_file_boundaries_and_middle_of_page_cursor() {
        let sources = [
            source("a.rs", "one\ntwo\nthree\nfour\n".into()),
            source("b.rs", "end\n".into()),
        ];
        let start = Cursor { file: 9, line: 1 };
        let [a, b] = halves(&start, &sources, 0..4).unwrap();
        assert_eq!(a.end, Cursor { file: 9, line: 3 });
        assert_eq!(b.end, Cursor { file: 11, line: 0 });
        assert_eq!(a.proof[0]["from"], 2);
        assert_eq!(b.proof[0]["from"], 4);
        assert_eq!(b.proof[1]["from"], 1);
        assert!(a.body.contains("lines 2..3 of 4"));
        assert!(b.body.contains("lines 4..4 of 4"));
        assert!(!a.body.contains("four"));
        assert!(b.body.contains("four") && b.body.contains("end"));
    }
    #[test]
    fn resumes_inside_a_file_across_limited_batches_without_gaps_or_duplication() {
        let src = [
            source(
                "one.txt",
                "already seen\n".to_owned() + &"中文 left\n".repeat(13),
            ),
            source("empty.txt", String::new()),
            source("last.txt", "right\n".repeat(103)),
        ];
        let meter = metering::Meter::new(&BotDefinition::default(), 1024);
        let mut cursor = Cursor { file: 9, line: 1 };
        let mut bodies = String::new();
        let mut empties = 0;
        while cursor.file < 12 {
            let packets = pack(&cursor, &src[cursor.file - 9..], &meter, 137, 2).unwrap();
            assert!((1..=2).contains(&packets.len()));
            for packet in packets {
                assert!(meter.count(&packet.body) <= 137);
                bodies.push_str(&packet.body);
                for proof in packet.proof {
                    let expected = &src[cursor.file - 9];
                    assert_eq!(proof["path"], expected.path);
                    assert_eq!(proof["from"], cursor.line + 1);
                    assert_eq!(proof["calls"], json!(["call"]));
                    assert_eq!(proof["version"], "version");
                    assert_eq!(proof["total"], expected.lines);
                    let through = proof["through"].as_u64().unwrap() as u32;
                    if through == 0 {
                        empties += 1;
                    }
                    if through == expected.lines {
                        cursor.file += 1;
                        cursor.line = 0;
                    } else {
                        assert!(through > cursor.line);
                        cursor.line = through;
                    }
                }
                assert_eq!(packet.end, cursor);
            }
        }
        assert_eq!(cursor, Cursor { file: 12, line: 0 });
        assert_eq!(empties, 1);
        assert!(!bodies.contains("already seen"));
        assert_eq!(bodies.matches("中文 left").count(), 13);
        assert_eq!(bodies.matches("right").count(), 103);
    }

    #[test]
    fn one_oversized_line_fails_closed_and_an_unrequested_tail_is_not_consumed() {
        let meter = metering::Meter::new(&BotDefinition::default(), 1024);
        let input = [source("src/a.rs", "one\n".to_owned() + &"z".repeat(300))];
        let one = pack(&Cursor::default(), &input, &meter, 100, 1).unwrap();
        assert_eq!(one[0].end, Cursor { file: 0, line: 1 });
        assert!(pack(&one[0].end, &input, &meter, 100, 1).is_err());
        assert!(pack(&Cursor::default(), &input, &meter, 100, 0)
            .unwrap()
            .is_empty());
        assert!(pack(&Cursor::default(), &[], &meter, 100, 1)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn measured_packets_stay_close_to_the_window_and_preserve_raw_source() {
        let meter = metering::Meter::new(&BotDefinition::default(), 1024);
        let line = "println!(\"text\");\n";
        let files = [source("a.rs", line.repeat(300))];
        let packets = pack(&Cursor::default(), &files, &meter, 1024, 10).unwrap();
        assert!(packets.len() > 1);
        for packet in packets.iter().take(packets.len() - 1) {
            assert!((950..=1024).contains(&meter.count(&packet.body)));
            assert!(packet.body.contains(line));
        }
    }
}
