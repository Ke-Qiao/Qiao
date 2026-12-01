use crate::{background, check_log, print_json};
use anyhow::{Result, ensure};
use qiao_core::Inbox;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
    thread,
    time::Duration,
};

#[derive(Clone, Copy, clap::ValueEnum, Default)]
pub enum Format {
    #[default]
    Json,
    Table,
}

pub fn show(
    value: &impl Serialize,
    format: Format,
    array_key: Option<&str>,
    columns: &[&str],
) -> Result<()> {
    if matches!(format, Format::Json) {
        return print_json(value);
    }
    let value = serde_json::to_value(value)?;
    let data = array_key.map_or(&value, |k| &value[k]);
    let rows = data
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_else(|| std::slice::from_ref(data));
    let mut out = io::stdout().lock();
    writeln!(out, "{}", columns.join("\t").to_uppercase())?;
    for row in rows {
        let mut cells = Vec::new();
        for col in columns {
            let cell = col.split('.').fold(row, |v, k| &v[k]);
            let s = match cell {
                Value::Null => "—".into(),
                Value::String(s) => s.clone(),
                v => v.to_string(),
            };
            cells.push(s.split_whitespace().collect::<Vec<_>>().join(" "));
        }
        writeln!(out, "{}", cells.join("\t"))?;
    }
    Ok(())
}

pub fn line(v: &impl Serialize) -> Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, v)?;
    writeln!(out)?;
    out.flush()?;
    Ok(())
}

fn pause() {
    thread::sleep(Duration::from_millis(150));
}

fn finished(db: &Path, inbox: &Inbox) -> Result<bool> {
    let d = background::status(db)?;
    Ok(match d.state.as_str() {
        "starting" | "running" | "stopping" => false,
        "idle" | "released" => {
            matches!(inbox.task_counts()?.0, "completed" | "failed" | "cancelled")
        }
        _ => true,
    })
}

pub fn events(db: &Path, mut after: i64, limit: usize, follow: bool) -> Result<()> {
    let inbox = Inbox::open_read_only(db)?;
    if !follow {
        return print_json(&inbox.events(after, limit)?);
    }
    loop {
        let done = finished(db, &inbox)?;
        let events = inbox.events(after, limit)?;
        for e in &events {
            line(e)?;
            after = e.seq;
        }
        if events.len() == limit {
            continue;
        }
        if done {
            return Ok(());
        }
        pause();
    }
}

fn attempt_finished(inbox: &Inbox, task: i64, n: u32) -> Result<bool> {
    Ok(inbox
        .attempts(task)?
        .iter()
        .any(|a| a.number == n && !matches!(a.status.as_str(), "queued" | "claimed")))
}

pub fn activity(
    db: &Path,
    task: i64,
    n: u32,
    mut after: i64,
    limit: usize,
    follow: bool,
) -> Result<()> {
    let inbox = Inbox::open_read_only(db)?;
    if !follow {
        return print_json(&inbox.activity(task, n, after, limit)?);
    }
    loop {
        let done = attempt_finished(&inbox, task, n)? || finished(db, &inbox)?;
        let page = inbox.activity(task, n, after, limit)?;
        for event in &page.events {
            line(event)?;
        }
        after = page.next_cursor;
        if page.events.len() == limit {
            continue;
        }
        if done {
            return Ok(());
        }
        pause();
    }
}

pub fn check(
    db: &Path,
    task: i64,
    n: u32,
    mut offset: u64,
    limit: usize,
    raw: bool,
    follow: bool,
) -> Result<()> {
    let inbox = Inbox::open_read_only(db)?;
    loop {
        let done = follow && finished(db, &inbox)?;
        let page = check_log::read(db, task, n, offset, limit)?;
        if raw {
            let mut out = io::stdout().lock();
            out.write_all(&page.data)?;
            out.flush()?;
        } else if !follow {
            return print_json(&page);
        } else if !page.data.is_empty() {
            line(&page)?;
        }
        if !follow {
            return Ok(());
        }
        offset = page.next_offset;
        if page.has_more {
            continue;
        }
        if done || !matches!(page.status.as_str(), "queued" | "claimed") {
            return Ok(());
        }
        pause();
    }
}

fn tail_offset(file: &mut File, lines: usize) -> Result<u64> {
    let size = file.metadata()?.len();
    if lines == 0 {
        return Ok(size);
    }
    let mut ends = 0;
    let mut pos = size;
    let mut buf = [0; 8192];
    while pos > 0 {
        let n = pos.min(buf.len() as u64) as usize;
        pos -= n as u64;
        file.seek(SeekFrom::Start(pos))?;
        file.read_exact(&mut buf[..n])?;
        for i in (0..n).rev() {
            if buf[i] == b'\n' && pos + i as u64 + 1 < size {
                ends += 1;
                if ends == lines {
                    return Ok(pos + i as u64 + 1);
                }
            }
        }
    }
    Ok(0)
}

fn log_bytes(
    db: &Path,
    offset: &mut u64,
    emit: &mut impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    if let Some(mut f) = background::read_log(db)? {
        let len = f.metadata()?.len();
        if *offset > len {
            *offset = 0;
        }
        f.seek(SeekFrom::Start(*offset))?;
        let mut buf = [0; 8192];
        while *offset < len {
            let n = ((len - *offset) as usize).min(buf.len());
            let n = f.read(&mut buf[..n])?;
            if n == 0 {
                break;
            }
            emit(&buf[..n])?;
            *offset += n as u64;
        }
    }
    Ok(())
}

pub fn driver_log(db: &Path, lines: usize, follow: bool) -> Result<()> {
    let inbox = Inbox::open_read_only(db)?;
    let mut offset = background::read_log(db)?
        .map(|mut f| tail_offset(&mut f, lines))
        .transpose()?
        .unwrap_or(0);
    loop {
        let done = !follow || finished(db, &inbox)?;
        log_bytes(db, &mut offset, &mut |data| {
            let mut out = io::stdout().lock();
            out.write_all(data)?;
            out.flush()?;
            Ok(())
        })?;
        if done {
            return Ok(());
        }
        pause();
    }
}

pub fn follow_run(db: &Path) -> Result<()> {
    let inbox = Inbox::open_read_only(db)?;
    let mut cursor = 0;
    let mut log_offset = 0;
    let mut positions = BTreeMap::new();
    loop {
        let driver = background::status(db)?;
        let done = !matches!(driver.state.as_str(), "starting" | "running" | "stopping");
        loop {
            let events = inbox.events(cursor, 1000)?;
            for e in &events {
                line(&json!({"type":"event","event":e}))?;
                cursor = e.seq;
            }
            if events.len() < 1000 {
                break;
            }
        }
        for t in inbox.inventory_tasks()?.1 {
            for a in inbox.attempts(t.id)? {
                let (after, offset, drained) =
                    positions.entry((t.id, a.number)).or_insert((0, 0, false));
                if *drained {
                    continue;
                }
                if t.agent == "integrator" {
                    loop {
                        let p = check_log::read(db, t.id, a.number, *offset, 65536)?;
                        if !p.data.is_empty() {
                            line(&json!({"type":"check_log","page":p}))?;
                        }
                        *offset = p.next_offset;
                        if !p.has_more {
                            break;
                        }
                    }
                } else {
                    loop {
                        let page = inbox.activity(t.id, a.number, *after, 1000)?;
                        for e in &page.events {
                            line(
                                &json!({"type":"activity","task":t.id,"attempt":a.number,"event":e}),
                            )?;
                        }
                        *after = page.next_cursor;
                        if page.events.len() < 1000 {
                            break;
                        }
                    }
                }
                *drained = !matches!(a.status.as_str(), "queued" | "claimed" | "blocked");
            }
        }
        log_bytes(db, &mut log_offset, &mut |data| {
            line(&json!({"type":"driver_log","text":String::from_utf8_lossy(data)}))
        })?;
        if done {
            line(&json!({"type":"driver","driver":driver}))?;
            ensure!(
                driver.state == "completed",
                "driver ended in state {}",
                driver.state
            );
            return Ok(());
        }
        pause();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tail_preserves_an_unterminated_line_across_buffer_boundaries() -> Result<()> {
        let mut file = tempfile::tempfile()?;
        assert_eq!(tail_offset(&mut file, 1)?, 0);
        file.write_all(&[b'x'; 9000])?;
        file.write_all(b"\nsecond\nthird")?;
        assert_eq!(tail_offset(&mut file, 0)?, 9013);
        assert_eq!(tail_offset(&mut file, 1)?, 9008);
        assert_eq!(tail_offset(&mut file, 2)?, 9001);
        assert_eq!(tail_offset(&mut file, 3)?, 0);
        Ok(())
    }
}
