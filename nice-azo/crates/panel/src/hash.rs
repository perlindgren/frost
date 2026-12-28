//! SHA-256, in this package, for one reason: the panel has to say *which bytes* are installed,
//! and a hash is the only answer that does not depend on a build step having remembered to stamp
//! something. The workspace's dependency rule allows adding a crate, and `sha2` would be the
//! ordinary choice; this is the choice that keeps a device panel's dependency graph the size of
//! a device panel.
//!
//! The implementation is the FIPS 180-4 one, and the test module below holds it to the published
//! digests: the empty string and `"abc"` from the standard's own example set, and the million-byte
//! one, which runs to 15 625 blocks and so exercises both the chaining of the state across blocks
//! and the 64-bit length suffix - where an implementation that works on a small file and quietly
//! breaks on a 380 KB one actually shows up. On top of that, the panel's output was compared with
//! `Get-FileHash` on the real `niceazo.dll`, a second implementation from the operating system
//! with no shared code, and the two agreed to the last character.

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// The digest of `bytes`, lowercase hex, 64 characters.
pub fn hex(bytes: &[u8]) -> String {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    // The message, padded as the standard says: a one bit, then zeros, then the length in bits
    // as a 64-bit big-endian integer, so that the whole thing is a multiple of 64 bytes.
    let bits = (bytes.len() as u64).wrapping_mul(8);
    let mut body = bytes.to_vec();
    body.push(0x80);
    while body.len() % 64 != 56 {
        body.push(0);
    }
    body.extend_from_slice(&bits.to_be_bytes());

    let mut w = [0u32; 64];
    for block in body.chunks(64) {
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, value) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(value);
        }
    }
    h.iter().map(|word| format!("{word:08x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::hex;

    /// The two examples FIPS 180-4 prints, which every conforming implementation must produce.
    #[test]
    fn the_two_digests_the_standard_prints() {
        assert_eq!(
            hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    /// A million `a`s: 15 625 blocks, so the state has to chain and the length suffix has to be
    /// right. A one-block message cannot tell a wrong `h` update from a wrong padding rule.
    #[test]
    fn a_million_bytes_of_one_letter() {
        assert_eq!(
            hex(&[b'a'; 1_000_000]),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    /// The property the panel actually depends on: different bytes, different digest - and the
    /// same bytes, the same digest, twice, because a "which build is this" answer that is not
    /// stable is worse than no answer.
    #[test]
    fn one_byte_apart_is_a_different_answer() {
        let built = hex(b"niceazo 0.1.0 built at sixteen forty two");
        assert_eq!(built, hex(b"niceazo 0.1.0 built at sixteen forty two"));
        assert_ne!(built, hex(b"niceazo 0.1.0 built at sixteen forty three"));
        assert_eq!(built.len(), 64, "a SHA-256 in hex is 64 characters");
    }
}
