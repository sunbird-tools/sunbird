#![allow(non_upper_case_globals)]

#[cfg(not(test))] mod plugin;

use std::{
   cell::RefCell,
   collections::HashMap,
};

const kdf_salt: &[u8] = b"sunbird.secret-messages.v1";
const kdf_iterations: u32 = 1024;
const blob_version: u8 = 1;
const min_stream: usize = 116;
const block_size: usize = 64;
const tag_len: usize = 16;
const min_blob: usize = 29;
const zwc: [char; 4] = ['\u{2061}', '\u{2062}', '\u{2063}', '\u{2064}'];

thread_local! {
   static derived: RefCell<HashMap<String, [u8; 32]>> = RefCell::new(HashMap::new());
}

fn zwc_value(char: char) -> Option<u8> {
   match char {
      '\u{2061}' => Some(0),
      '\u{2062}' => Some(1),
      '\u{2063}' => Some(2),
      '\u{2064}' => Some(3),
      _ => None,
   }
}

fn blob_to_stream(bytes: &[u8]) -> String {
   let mut out = String::with_capacity(bytes.len().saturating_mul(12));
   for byte in bytes {
      out.push(zwc[usize::from((byte >> 6) & 3)]);
      out.push(zwc[usize::from((byte >> 4) & 3)]);
      out.push(zwc[usize::from((byte >> 2) & 3)]);
      out.push(zwc[usize::from(byte & 3)]);
   }
   out
}

fn stream_to_blob(stream: &str) -> Option<Vec<u8>> {
   let mut out = Vec::with_capacity(stream.chars().count() / 4);
   let mut byte = 0u8;
   let mut filled = 0u8;
   for char in stream.chars() {
      let value = zwc_value(char)?;
      byte = (byte << 2) | value;
      filled += 1;
      if filled == 4 {
         out.push(byte);
         byte = 0;
         filled = 0;
      }
   }
   (filled == 0).then_some(out)
}

fn zwc_stream(content: &str) -> String {
   content
      .chars()
      .filter(|char| zwc_value(*char).is_some())
      .collect()
}

fn embed_stream_at(cover: &str, stream: &str, index: usize) -> String {
   if cover.is_empty() {
      return stream.to_owned();
   }
   let words = cover.split(' ').collect::<Vec<_>>();
   if words.len() < 2 {
      return format!("{cover}{stream}");
   }
   let index = index.min(words.len() - 2);
   let mut out = String::with_capacity(cover.len() + stream.len() + words.len());
   for (at, word) in words.iter().enumerate() {
      if at > 0 {
         out.push(' ');
      }
      if at == index + 1 {
         out.push_str(stream);
      }
      out.push_str(word);
   }
   out
}

fn sha256(message: &[u8]) -> [u8; 32] {
   const k: [u32; 64] = [
      0x428A_2F98,
      0x7137_4491,
      0xB5C0_FBCF,
      0xE9B5_DBA5,
      0x3956_C25B,
      0x59F1_11F1,
      0x923F_82A4,
      0xAB1C_5ED5,
      0xD807_AA98,
      0x1283_5B01,
      0x2431_85BE,
      0x550C_7DC3,
      0x72BE_5D74,
      0x80DE_B1FE,
      0x9BDC_06A7,
      0xC19B_F174,
      0xE49B_69C1,
      0xEFBE_4786,
      0x0FC1_9DC6,
      0x240C_A1CC,
      0x2DE9_2C6F,
      0x4A74_84AA,
      0x5CB0_A9DC,
      0x76F9_88DA,
      0x983E_5152,
      0xA831_C66D,
      0xB003_27C8,
      0xBF59_7FC7,
      0xC6E0_0BF3,
      0xD5A7_9147,
      0x06CA_6351,
      0x1429_2967,
      0x27B7_0A85,
      0x2E1B_2138,
      0x4D2C_6DFC,
      0x5338_0D13,
      0x650A_7354,
      0x766A_0ABB,
      0x81C2_C92E,
      0x9272_2C85,
      0xA2BF_E8A1,
      0xA81A_664B,
      0xC24B_8B70,
      0xC76C_51A3,
      0xD192_E819,
      0xD699_0624,
      0xF40E_3585,
      0x106A_A070,
      0x19A4_C116,
      0x1E37_6C08,
      0x2748_774C,
      0x34B0_BCB5,
      0x391C_0CB3,
      0x4ED8_AA4A,
      0x5B9C_CA4F,
      0x682E_6FF3,
      0x748F_82EE,
      0x78A5_636F,
      0x84C8_7814,
      0x8CC7_0208,
      0x90BE_FFFA,
      0xA450_6CEB,
      0xBEF9_A3F7,
      0xC671_78F2,
   ];
   let mut state = [
      0x6A09_E667,
      0xBB67_AE85,
      0x3C6E_F372,
      0xA54F_F53A,
      0x510E_527F,
      0x9B05_688C,
      0x1F83_D9AB,
      0x5BE0_CD19,
   ];
   let mut block = [0u8; block_size];
   let (chunks, rest) = message.as_chunks::<block_size>();
   for chunk in chunks {
      block.copy_from_slice(chunk);
      sha256_block(&mut state, &block, &k);
   }
   block = [0u8; block_size];
   block[..rest.len()].copy_from_slice(rest);
   block[rest.len()] = 0x80;
   let bits = u64::try_from(message.len())
      .map_or(u64::MAX, |len| len.wrapping_mul(8))
      .to_be_bytes();
   if rest.len() < block_size - 8 {
      block[block_size - 8..].copy_from_slice(&bits);
      sha256_block(&mut state, &block, &k);
   } else {
      sha256_block(&mut state, &block, &k);
      block = [0u8; block_size];
      block[block_size - 8..].copy_from_slice(&bits);
      sha256_block(&mut state, &block, &k);
   }
   let mut out = [0u8; 32];
   for (word, byte) in state.iter().zip(out.as_chunks_mut::<4>().0) {
      byte.copy_from_slice(&word.to_be_bytes());
   }
   out
}

fn sha256_block(state: &mut [u32; 8], block: &[u8; block_size], k: &[u32; 64]) {
   let mut w = [0u32; 64];
   for (word, chunk) in w.iter_mut().zip(block.as_chunks::<4>().0) {
      *word = u32::from_be_bytes(*chunk);
   }
   for at in 16..64 {
      let x = w[at - 15];
      let y = w[at - 2];
      let sigma0 = (x.rotate_right(7) ^ x.rotate_right(18)) ^ (x >> 3);
      let sigma1 = (y.rotate_right(17) ^ y.rotate_right(19)) ^ (y >> 10);
      w[at] = w[at - 16]
         .wrapping_add(sigma0)
         .wrapping_add(w[at - 7])
         .wrapping_add(sigma1);
   }
   let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
   for at in 0..64 {
      let big1 = (e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25))
         .wrapping_add((e & f) ^ (!e & g))
         .wrapping_add(h)
         .wrapping_add(k[at])
         .wrapping_add(w[at]);
      let big0 = (a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22))
         .wrapping_add((a & b) ^ (a & c) ^ (b & c));
      h = g;
      g = f;
      f = e;
      e = d.wrapping_add(big1);
      d = c;
      c = b;
      b = a;
      a = big1.wrapping_add(big0);
   }
   state[0] = state[0].wrapping_add(a);
   state[1] = state[1].wrapping_add(b);
   state[2] = state[2].wrapping_add(c);
   state[3] = state[3].wrapping_add(d);
   state[4] = state[4].wrapping_add(e);
   state[5] = state[5].wrapping_add(f);
   state[6] = state[6].wrapping_add(g);
   state[7] = state[7].wrapping_add(h);
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
   let mut block_key = [0u8; block_size];
   if key.len() > block_size {
      let hashed = sha256(key);
      block_key[..32].copy_from_slice(&hashed);
   } else {
      block_key[..key.len()].copy_from_slice(key);
   }
   let mut inner = Vec::with_capacity(block_size + data.len());
   inner.extend(block_key.iter().map(|byte| byte ^ 0x36));
   inner.extend_from_slice(data);
   let hashed = sha256(&inner);
   let mut outer = Vec::with_capacity(block_size + 32);
   outer.extend(block_key.iter().map(|byte| byte ^ 0x5C));
   outer.extend_from_slice(&hashed);
   sha256(&outer)
}

fn pbkdf2_sha256(password: &[u8], salt: &[u8], iterations: u32, key_len: usize) -> Vec<u8> {
   let mut out = vec![0u8; key_len];
   let mut counter = 1u32;
   for block in out.chunks_mut(32) {
      let mut input = Vec::with_capacity(salt.len() + 4);
      input.extend_from_slice(salt);
      input.extend_from_slice(&counter.to_be_bytes());
      let mut u = hmac_sha256(password, &input);
      let mut t = u;
      for _ in 1..iterations {
         u = hmac_sha256(password, &u);
         for (target, source) in t.iter_mut().zip(u.iter()) {
            *target ^= *source;
         }
      }
      block.copy_from_slice(&t[..block.len()]);
      counter = counter.wrapping_add(1);
   }
   out
}

fn derive_key(password: &str) -> [u8; 32] {
   derived.with_borrow_mut(|keys| {
      if let Some(&key) = keys.get(password) {
         return key;
      }
      let bytes = pbkdf2_sha256(password.as_bytes(), kdf_salt, kdf_iterations, 32);
      let mut key = [0u8; 32];
      for (target, source) in key.iter_mut().zip(bytes.iter()) {
         *target = *source;
      }
      keys.insert(password.to_owned(), key);
      key
   })
}

fn quarter_round(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
   state[a] = state[a].wrapping_add(state[b]);
   state[d] = (state[d] ^ state[a]).rotate_left(16);
   state[c] = state[c].wrapping_add(state[d]);
   state[b] = (state[b] ^ state[c]).rotate_left(12);
   state[a] = state[a].wrapping_add(state[b]);
   state[d] = (state[d] ^ state[a]).rotate_left(8);
   state[c] = state[c].wrapping_add(state[d]);
   state[b] = (state[b] ^ state[c]).rotate_left(7);
}

fn chacha20_xor(key: &[u8; 32], nonce: &[u8; 12], data: &[u8], counter: u32) -> Vec<u8> {
   let mut state = [
      0x6170_7865,
      0x3320_646E,
      0x7962_2D32,
      0x6B20_6574,
      0,
      0,
      0,
      0,
      0,
      0,
      0,
      0,
      0,
      0,
      0,
      0,
   ];
   for at in 0..8 {
      state[4 + at] = u32::from_le_bytes([
         key[at * 4],
         key[at * 4 + 1],
         key[at * 4 + 2],
         key[at * 4 + 3],
      ]);
   }
   for at in 0..3 {
      state[13 + at] = u32::from_le_bytes([
         nonce[at * 4],
         nonce[at * 4 + 1],
         nonce[at * 4 + 2],
         nonce[at * 4 + 3],
      ]);
   }
   let mut out = Vec::with_capacity(data.len());
   let mut counter = counter;
   for chunk in data.chunks(block_size) {
      state[12] = counter;
      let mut working = state;
      for _ in 0..10 {
         quarter_round(&mut working, 0, 4, 8, 12);
         quarter_round(&mut working, 1, 5, 9, 13);
         quarter_round(&mut working, 2, 6, 10, 14);
         quarter_round(&mut working, 3, 7, 11, 15);
         quarter_round(&mut working, 0, 5, 10, 15);
         quarter_round(&mut working, 1, 6, 11, 12);
         quarter_round(&mut working, 2, 7, 8, 13);
         quarter_round(&mut working, 3, 4, 9, 14);
      }
      let mut block = [0u8; block_size];
      for at in 0..16 {
         let word = working[at].wrapping_add(state[at]).to_le_bytes();
         block[at * 4..at * 4 + 4].copy_from_slice(&word);
      }
      for (at, byte) in chunk.iter().enumerate() {
         out.push(byte ^ block[at]);
      }
      counter = counter.wrapping_add(1);
   }
   out
}

fn equal_bytes(left: &[u8], right: &[u8]) -> bool {
   if left.len() != right.len() {
      return false;
   }
   let mut difference = 0u8;
   for (&left, &right) in left.iter().zip(right) {
      difference |= left ^ right;
   }
   difference == 0
}

fn seal_secret(secret: &str, password: &str, nonce: [u8; 12]) -> Vec<u8> {
   let key = derive_key(password);
   let cipher = chacha20_xor(&key, &nonce, secret.as_bytes(), 0);
   let mut signed = Vec::with_capacity(nonce.len() + cipher.len());
   signed.extend_from_slice(&nonce);
   signed.extend_from_slice(&cipher);
   let tag = hmac_sha256(&key, &signed);
   let mut blob = Vec::with_capacity(1 + nonce.len() + cipher.len() + tag_len);
   blob.push(blob_version);
   blob.extend_from_slice(&nonce);
   blob.extend_from_slice(&cipher);
   blob.extend_from_slice(&tag[..tag_len]);
   blob
}

fn unlock_blob(bytes: &[u8], password: &str) -> Option<String> {
   if bytes.len() < min_blob || bytes.first().copied() != Some(blob_version) {
      return None;
   }
   let nonce = <[u8; 12]>::try_from(&bytes[1..13]).ok()?;
   let cipher = bytes.get(13..bytes.len() - tag_len)?;
   let tag = bytes.get(bytes.len() - tag_len..)?;
   let key = derive_key(password);
   let mut signed = Vec::with_capacity(nonce.len() + cipher.len());
   signed.extend_from_slice(&nonce);
   signed.extend_from_slice(cipher);
   let expected = hmac_sha256(&key, &signed);
   if !equal_bytes(&expected[..tag_len], tag) {
      return None;
   }
   let plain = chacha20_xor(&key, &nonce, cipher, 0);
   Some(String::from_utf8_lossy(&plain).into_owned())
}

fn decrypt_steg(content: &str, password: &str) -> Option<String> {
   if password.is_empty() {
      return None;
   }
   let stream = zwc_stream(content);
   let length = stream.chars().count();
   if length < min_stream || !length.is_multiple_of(4) {
      return None;
   }
   let blob = stream_to_blob(&stream)?;
   unlock_blob(&blob, password)
}

fn has_secret(content: &str) -> bool {
   let total = content
      .chars()
      .filter(|char| zwc_value(*char).is_some())
      .count();
   total >= min_stream && total.is_multiple_of(4)
}

fn escape_markup(value: &str) -> String {
   let mut out = String::with_capacity(value.len());
   for char in value.chars() {
      if char.is_ascii_punctuation() {
         out.push('\\');
      }
      out.push(char);
   }
   out
}

#[cfg(test)]
mod tests {
   use super::*;

   const fixed_nonce: [u8; 12] = [
      0x0B, 0x30, 0x55, 0x7A, 0x9F, 0xC4, 0xE9, 0x0E, 0x33, 0x58, 0x7D, 0xA2,
   ];
   const fixed_secret: &str = "meet at the old clock\nbring the blue key";
   const fixed_blob: &str = "010b30557a9fc4e90e33587da25f6611ab70f2b50f0bef1a0c2550bbc2ccf630d2b2f169bad8885ac22feb19607017896b1dd581437e66daebeb67fb411f239fc408e817ee";

   fn hex(bytes: &[u8]) -> String {
      let digits = b"0123456789abcdef";
      let mut out = String::with_capacity(bytes.len() * 2);
      for byte in bytes {
         out.push(char::from(digits[usize::from(byte >> 4)]));
         out.push(char::from(digits[usize::from(byte & 0xF)]));
      }
      out
   }

   fn unhex(text: &str) -> Vec<u8> {
      assert!(text.len().is_multiple_of(2));
      text
         .as_bytes()
         .chunks_exact(2)
         .map(|pair| {
            let pair = std::str::from_utf8(pair).expect("ascii hex");
            u8::from_str_radix(pair, 16).expect("hex pair")
         })
         .collect()
   }

   #[test]
   fn sha256_matches_known_vectors() {
      assert_eq!(
         hex(&sha256(b"")),
         "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
      );
      assert_eq!(
         hex(&sha256(b"abc")),
         "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
      );
      for (len, expected) in [
         (
            55,
            "463eb28e72f82e0a96c0a4cc53690c571281131f672aa229e0d45ae59b598b59",
         ),
         (
            56,
            "da2ae4d6b36748f2a318f23e7ab1dfdf45acdc9d049bd80e59de82a60895f562",
         ),
         (
            57,
            "2fe741af801cc238602ac0ec6a7b0c3a8a87c7fc7d7f02a3fe03d1c12eac4d8f",
         ),
         (
            63,
            "29af2686fd53374a36b0846694cc342177e428d1647515f078784d69cdb9e488",
         ),
         (
            64,
            "fdeab9acf3710362bd2658cdc9a29e8f9c757fcf9811603a8c447cd1d9151108",
         ),
         (
            65,
            "4bfd2c8b6f1eec7a2afeb48b934ee4b2694182027e6d0fc075074f2fabb31781",
         ),
      ] {
         let input = (0..len).collect::<Vec<u8>>();
         assert_eq!(hex(&sha256(&input)), expected, "length {len}");
      }
   }

   #[test]
   fn hmac_matches_rfc_vectors() {
      assert_eq!(
         hex(&hmac_sha256(&[0x0B; 20], b"Hi There")),
         "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
      );
      assert_eq!(
         hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
         "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
      );
      assert_eq!(
         hex(&hmac_sha256(&"key".repeat(30).into_bytes(), b"data")),
         "943348ffa26f0ba8c0320cb96030b06f9fa63652a0e1a29119192c0c861e59b8"
      );
   }

   #[test]
   fn pbkdf2_matches_known_vectors() {
      assert_eq!(
         hex(&pbkdf2_sha256(b"password", b"salt", 1, 32)),
         "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
      );
      assert_eq!(
         hex(&pbkdf2_sha256(b"password", b"salt", 1024, 32)),
         "231afb7dcd2e860cfd58ab13372bd12c923076c3598a121960320f6fec8a5698"
      );
   }

   #[test]
   fn chacha20_matches_rfc_vector() {
      let key = std::array::from_fn(|at| at as u8);
      let nonce = [0, 0, 0, 0, 0, 0, 0, 0x4A, 0, 0, 0, 0];
      let plain = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
      assert_eq!(
         hex(&chacha20_xor(&key, &nonce, plain, 1)),
         "6e2e359a2568f98041ba0728dd0d6981e97e7aec1d4360c20a27afccfd9fae0b\
          f91b65c5524733ab8f593dabcd62b3571639d624e65152ab8f530c359f0861d8\
          07ca0dbf500d6a6156a38e088a22b65e52bc514d16ccf806818ce91ab7793736\
          5af90bbf74a35be6b40b8eedf2785e42874d"
      );
   }

   #[test]
   fn stream_round_trip() {
      let bytes = [0, 1, 63, 64, 255, 128, 17, 254];
      let stream = blob_to_stream(&bytes);
      assert!(stream.chars().all(|char| zwc_value(char).is_some()));
      assert_eq!(stream.chars().count(), bytes.len() * 4);
      assert_eq!(stream_to_blob(&stream).as_deref(), Some(&bytes[..]));
      assert_eq!(stream_to_blob(&stream[..stream.len() - 3]), None);
   }

   #[test]
   fn embed_preserves_cover_and_inserts_stream() {
      assert_eq!(embed_stream_at("", "stream", 0), "stream");
      assert_eq!(embed_stream_at("cover", "stream", 0), "coverstream");
      assert_eq!(embed_stream_at("a b c", "stream", 0), "a streamb c");
      assert_eq!(embed_stream_at("a b c", "stream", 1), "a b streamc");
      assert_eq!(embed_stream_at("a  b", "stream", 0), "a stream b");
      assert_eq!(embed_stream_at("a  b", "stream", 1), "a  streamb");
      assert_eq!(embed_stream_at(" a", "stream", 0), " streama");
      assert_eq!(embed_stream_at("a ", "stream", 0), "a stream");
   }

   #[test]
   fn fixed_blob_round_trips() {
      let blob = unhex(fixed_blob);
      assert_eq!(seal_secret(fixed_secret, "hunter2", fixed_nonce), blob);
      assert_eq!(unlock_blob(&blob, "hunter2").as_deref(), Some(fixed_secret));
      assert_eq!(unlock_blob(&blob, "wrong"), None);

      let stream = blob_to_stream(&blob);
      assert!(has_secret(&stream));
      assert_eq!(
         decrypt_steg(&format!("cover {stream} more"), "hunter2").as_deref(),
         Some(fixed_secret)
      );
   }

   #[test]
   fn empty_blob_decrypts_to_empty() {
      let blob = unhex("010b30557a9fc4e90e33587da2dd0e073858231d0bc57615a61acbffcf");
      assert_eq!(unlock_blob(&blob, "hunter2").as_deref(), Some(""));
      assert_eq!(unlock_blob(&blob, "wrong"), None);
   }

   #[test]
   fn has_secret_requires_aligned_stream() {
      assert!(!has_secret(""));
      assert!(!has_secret(&zwc[0].to_string()));
      assert!(!has_secret(&zwc[0].to_string().repeat(min_stream - 1)));
      assert!(has_secret(&zwc[0].to_string().repeat(min_stream)));
      assert!(!has_secret(&zwc[0].to_string().repeat(min_stream + 1)));
   }

   #[test]
   fn decrypt_steg_requires_password_and_content() {
      let blob = unhex(fixed_blob);
      let stream = blob_to_stream(&blob);
      assert_eq!(decrypt_steg(&stream, ""), None);
      assert_eq!(decrypt_steg("", "hunter2"), None);
      assert_eq!(decrypt_steg(&stream, "wrong"), None);
   }

   #[test]
   fn escape_markup_escapes_ascii_punctuation() {
      assert_eq!(escape_markup("a,b!c"), "a\\,b\\!c");
      assert_eq!(escape_markup("plain"), "plain");
      assert_eq!(escape_markup("\u{2061}"), "\u{2061}");
   }

   #[test]
   fn equal_bytes_is_length_sensitive() {
      assert!(equal_bytes(b"abc", b"abc"));
      assert!(!equal_bytes(b"abc", b"abd"));
      assert!(!equal_bytes(b"abc", b"ab"));
   }

   #[test]
   fn content_length_counts_utf16() {
      assert_eq!("a\u{1F600}b".encode_utf16().count(), 4);
   }
}
