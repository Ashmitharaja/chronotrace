//! BLAKE3 content ids and an RFC 6962-style Merkle tree with a streaming accumulator.

/// A 32-byte BLAKE3 digest.
pub type Hash = [u8; 32];

#[inline]
pub fn hash(data: &[u8]) -> Hash {
    *blake3::hash(data).as_bytes()
}

/// Root of the empty tree.
pub fn empty_root() -> Hash {
    hash(b"")
}

#[inline]
pub fn node_hash(left: &Hash, right: &Hash) -> Hash {
    let mut h = blake3::Hasher::new();
    h.update(&[0x01]);
    h.update(left);
    h.update(right);
    *h.finalize().as_bytes()
}

pub fn hex(h: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(h.len() * 2);
    for b in h {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 15) as usize] as char);
    }
    s
}

pub fn from_hex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

/// Streaming Merkle accumulator. Memory is O(log n); `root()` equals [`merkle_root_ref`].
#[derive(Clone, Debug, Default)]
pub struct MerkleAcc {
    peaks: Vec<(Hash, u32)>,
    n: u64,
}

impl MerkleAcc {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> u64 {
        self.n
    }

    pub fn is_empty(&self) -> bool {
        self.n == 0
    }

    pub fn push(&mut self, leaf: Hash) {
        let mut h = leaf;
        let mut height = 0u32;
        while let Some(&(p, ph)) = self.peaks.last() {
            if ph != height {
                break;
            }
            self.peaks.pop();
            h = node_hash(&p, &h);
            height += 1;
        }
        self.peaks.push((h, height));
        self.n += 1;
    }

    pub fn root(&self) -> Hash {
        let mut it = self.peaks.iter().rev();
        let Some(&(mut acc, _)) = it.next() else {
            return empty_root();
        };
        for (p, _) in it {
            acc = node_hash(p, &acc);
        }
        acc
    }
}

/// Reference (recursive) RFC 6962 Merkle tree hash. Used by tests.
pub fn merkle_root_ref(leaves: &[Hash]) -> Hash {
    match leaves.len() {
        0 => empty_root(),
        1 => leaves[0],
        n => {
            let k = 1usize << (usize::BITS - 1 - (n - 1).leading_zeros());
            node_hash(
                &merkle_root_ref(&leaves[..k]),
                &merkle_root_ref(&leaves[k..]),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acc_matches_reference() {
        let leaves: Vec<Hash> = (0u32..70).map(|i| hash(&i.to_le_bytes())).collect();
        for n in 0..leaves.len() {
            let mut acc = MerkleAcc::new();
            for l in &leaves[..n] {
                acc.push(*l);
            }
            assert_eq!(acc.root(), merkle_root_ref(&leaves[..n]), "n={n}");
        }
    }

    #[test]
    fn hex_roundtrip() {
        let h = hash(b"x");
        assert_eq!(from_hex(&hex(&h)).unwrap(), h.to_vec());
    }
}
