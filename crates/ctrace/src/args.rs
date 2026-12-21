//! Minimal, dependency-free argument parsing.
use std::collections::HashMap;

const VALUE_FLAGS: &[&str] = &[
    "o",
    "at",
    "level",
    "dict",
    "redact-keys",
    "channel",
    "format",
    "from",
    "to",
    "step",
    "size",
    "seed",
    "turns",
    "append",
    "service",
    "out-json",
    "out-md",
    "requests",
    "seeds",
];

#[derive(Debug, Default)]
pub struct Args {
    pos: Vec<String>,
    flags: HashMap<String, Option<String>>,
    pub rest: Vec<String>,
}

impl Args {
    pub fn parse(argv: &[String]) -> Args {
        let mut a = Args::default();
        let mut i = 0;
        while i < argv.len() {
            let s = &argv[i];
            if s == "--" {
                a.rest = argv[i + 1..].to_vec();
                break;
            }
            let key = s
                .strip_prefix("--")
                .or_else(|| s.strip_prefix('-').filter(|k| k.len() == 1));
            match key {
                Some(k) if k.contains('=') => {
                    let (k, v) = k.split_once('=').unwrap();
                    a.flags.insert(k.into(), Some(v.into()));
                }
                Some(k) if VALUE_FLAGS.contains(&k) && i + 1 < argv.len() => {
                    a.flags.insert(k.into(), Some(argv[i + 1].clone()));
                    i += 1;
                }
                Some(k) => {
                    a.flags.insert(k.into(), None);
                }
                None => a.pos.push(s.clone()),
            }
            i += 1;
        }
        a
    }

    pub fn has(&self, k: &str) -> bool {
        self.flags.contains_key(k)
    }

    pub fn get(&self, k: &str) -> Option<&str> {
        self.flags.get(k).and_then(|v| v.as_deref())
    }

    pub fn req(&self, k: &str) -> Result<&str, String> {
        self.get(k).ok_or_else(|| {
            format!(
                "missing required option {}{k}",
                if k.len() == 1 { "-" } else { "--" }
            )
        })
    }

    pub fn pos(&self, i: usize, what: &str) -> Result<&str, String> {
        self.pos
            .get(i)
            .map(String::as_str)
            .ok_or_else(|| format!("missing argument {what}"))
    }

    pub fn positionals(&self) -> &[String] {
        &self.pos
    }
}
