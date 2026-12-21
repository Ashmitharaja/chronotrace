//! The event model and its canonical leaf encoding (see docs/DESIGN.md §2).
use crate::hash::{self, Hash};
use crate::varint::{put_bytes, put_i64, put_u64};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum Kind {
    Request = 1,
    Response = 2,
    Error = 3,
    Notification = 4,
    Mark = 5,
}

impl Kind {
    pub fn from_u8(v: u8) -> Option<Kind> {
        Some(match v {
            1 => Kind::Request,
            2 => Kind::Response,
            3 => Kind::Error,
            4 => Kind::Notification,
            5 => Kind::Mark,
            _ => return None,
        })
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Request => "request",
            Kind::Response => "response",
            Kind::Error => "error",
            Kind::Notification => "notification",
            Kind::Mark => "mark",
        }
    }
    pub fn parse(s: &str) -> Option<Kind> {
        Some(match s {
            "request" => Kind::Request,
            "response" => Kind::Response,
            "error" => Kind::Error,
            "notification" => Kind::Notification,
            "mark" => Kind::Mark,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum Dir {
    ClientToServer = 0,
    ServerToClient = 1,
    Internal = 2,
}

impl Dir {
    pub fn from_u8(v: u8) -> Option<Dir> {
        Some(match v {
            0 => Dir::ClientToServer,
            1 => Dir::ServerToClient,
            2 => Dir::Internal,
            _ => return None,
        })
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Dir::ClientToServer => "c2s",
            Dir::ServerToClient => "s2c",
            Dir::Internal => "internal",
        }
    }
    pub fn parse(s: &str) -> Option<Dir> {
        Some(match s {
            "c2s" => Dir::ClientToServer,
            "s2c" => Dir::ServerToClient,
            "internal" => Dir::Internal,
            _ => return None,
        })
    }
}

/// An owned event as stored in a trace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub step: u64,
    pub ts_ns: i64,
    pub kind: Kind,
    pub dir: Dir,
    pub channel: String,
    pub name: String,
    pub corr: u64,
    pub handle: String,
    pub payload: Vec<u8>,
}

/// A borrowed event to append. The writer assigns the step.
#[derive(Clone, Copy, Debug)]
pub struct EventIn<'a> {
    pub ts_ns: i64,
    pub kind: Kind,
    pub dir: Dir,
    pub channel: &'a str,
    pub name: &'a str,
    pub corr: u64,
    pub handle: &'a str,
    pub payload: &'a [u8],
}

impl Event {
    pub fn as_in(&self) -> EventIn<'_> {
        EventIn {
            ts_ns: self.ts_ns,
            kind: self.kind,
            dir: self.dir,
            channel: &self.channel,
            name: &self.name,
            corr: self.corr,
            handle: &self.handle,
            payload: &self.payload,
        }
    }

    pub fn leaf_hash(&self) -> Hash {
        leaf_hash(self.step, &self.as_in())
    }
}

/// Merkle leaf for an event at `step`.
pub fn leaf_hash(step: u64, ev: &EventIn<'_>) -> Hash {
    leaf_hash_with_digest(step, ev, &hash::hash(ev.payload))
}

pub fn leaf_hash_with_digest(step: u64, ev: &EventIn<'_>, payload_digest: &Hash) -> Hash {
    let mut buf = Vec::with_capacity(64 + ev.channel.len() + ev.name.len() + ev.handle.len());
    buf.push(0x00);
    put_u64(&mut buf, step);
    put_i64(&mut buf, ev.ts_ns);
    buf.push(ev.kind as u8);
    buf.push(ev.dir as u8);
    put_bytes(&mut buf, ev.channel.as_bytes());
    put_bytes(&mut buf, ev.name.as_bytes());
    put_u64(&mut buf, ev.corr);
    put_bytes(&mut buf, ev.handle.as_bytes());
    put_u64(&mut buf, ev.payload.len() as u64);
    buf.extend_from_slice(payload_digest);
    hash::hash(&buf)
}
