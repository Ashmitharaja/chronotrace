#![allow(dead_code)]
use chronotrace_core::synth::{agent_run, SynthConfig};
use chronotrace_core::{Event, TraceReader, TraceWriter, WriterOptions};
use std::path::{Path, PathBuf};

pub fn tmp() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

pub fn synth(turns: usize, seed: u64) -> Vec<Event> {
    agent_run(SynthConfig {
        seed,
        turns,
        ..Default::default()
    })
}

pub fn write(
    path: &Path,
    events: &[Event],
    opts: WriterOptions,
) -> chronotrace_core::writer::WriteSummary {
    let mut w = TraceWriter::create(path, opts).unwrap();
    for e in events {
        w.append(e.as_in()).unwrap();
    }
    w.finish().unwrap()
}

pub fn read_all(path: &Path) -> Vec<Event> {
    let r = TraceReader::open(path).unwrap();
    r.iter().collect::<Result<Vec<_>, _>>().unwrap()
}

pub fn p(dir: &tempfile::TempDir, name: &str) -> PathBuf {
    dir.path().join(name)
}
