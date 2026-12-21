//! The header of a GGUF file another program left on this computer (or the user picked): read with
//! bounds, as untrusted input, for the few keys the module decides with. Tensors are never read.
//!
//! The layout, little-endian: `GGUF`, a `u32` version (2 or 3), `u64` tensor count, `u64` key–value
//! count, then the pairs — a key (`u64` length and bytes) and a value (`u32` type and data). At most
//! [`MAX_KVS`] pairs, keys of at most [`MAX_KEY`] bytes, and no more than [`MAX_HEADER`] bytes (nor
//! more than the file holds) are gone through. A kept string longer than [`MAX_KEPT`] is skipped,
//! not loaded; every other value, arrays included, is skipped by seeking — a string array element
//! by element (`tokenizer.ggml.tokens` is many MB), any other with checked arithmetic and no
//! allocation. An array of arrays is refused.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

const MAX_KVS: u64 = 4096;
const MAX_KEY: u64 = 256;
const MAX_KEPT: u64 = 256;
const MAX_HEADER: u64 = 64 << 20;

/// Architectures that are not a chat model by themselves: embedding and reranking models, image
/// generators, vision projectors, draft heads. Lower case, as `general.architecture` is written.
pub const NOT_CHAT_ARCHS: &[&str] = &[
    "bert", "nomic-bert", "nomic-bert-moe", "jina-bert-v2", "jina-bert-v3", "t5encoder", "neo-bert", "modern-bert",
    "flux", "qwen_image", "dflash", "clip",
];

const STRING: u32 = 8;
const ARRAY: u32 = 9;

/// What the module keeps of a header.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Header {
    pub architecture: Option<String>,
    /// `general.type`: `model`, `adapter`, `mmproj`, …
    pub kind: Option<String>,
    pub name: Option<String>,
    pub file_type: Option<u64>,
    /// `<architecture>.context_length`.
    pub context_length: Option<u64>,
    pub split_count: Option<u64>,
    /// Whether `tokenizer.chat_template` is there (its text is not kept).
    pub chat_template: bool,
}

impl Header {
    /// `general.file_type` as the quantisation's usual name.
    pub fn quant(&self) -> Option<&'static str> {
        Some(match self.file_type? {
            2 => "Q4_0",
            7 => "Q8_0",
            11 => "Q3_K_S",
            12 => "Q3_K_M",
            14 => "Q4_K_S",
            15 => "Q4_K_M",
            16 => "Q5_K_S",
            17 => "Q5_K_M",
            18 => "Q6_K",
            30 => "IQ4_XS",
            38 => "MXFP4",
            _ => "other",
        })
    }
}

/// The quantisation a file's name says (`Qwen4-35B-A3B-UD-Q4_K_XL.gguf` → `UD-Q4_K_XL`), the last
/// one in it: a part between `-` or `.` (or after a `_`) shaped like `Q4_K_M`, `IQ4_XS`, `Q8_0`,
/// `TQ1_0`, `BF16`, `F16`, `F32` or `MXFP4`. Upper case.
pub fn quant_in_name(name: &str) -> Option<String> {
    let stem = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let stem = stem.strip_suffix(".gguf").or_else(|| stem.strip_suffix(".GGUF")).unwrap_or(stem).to_ascii_uppercase();
    let shaped = |q: &str| {
        if matches!(q, "BF16" | "F16" | "F32" | "MXFP4") {
            return true;
        }
        let rest = q.strip_prefix("IQ").or_else(|| q.strip_prefix("TQ")).or_else(|| q.strip_prefix('Q'));
        let Some(rest) = rest.filter(|_| q.len() <= 10) else { return false };
        let mut parts = rest.split('_');
        let bits = parts.next().unwrap_or("");
        bits.len() == 1 && matches!(bits.as_bytes()[0], b'1'..=b'8') && parts.all(|p| (1..=3).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric()))
    };
    let parts: Vec<&str> = stem.split(['-', '.']).collect();
    parts.iter().enumerate().rev().find_map(|(i, part)| {
        let q = std::iter::once(0).chain(part.match_indices('_').map(|(at, _)| at + 1)).map(|at| &part[at..]).find(|q| shaped(q))?;
        Some(if i > 0 && parts[i - 1] == "UD" && q.len() == part.len() { format!("UD-{q}") } else { q.to_string() })
    })
}

/// Why a file is not read as GGUF. Every one is "not GGUF" to the module.
pub type Refused = String;

/// Opens `path` to read, only when what is opened is a regular file: not through a final link, and
/// without blocking — a FIFO put where a file was is refused, not waited on. Everything after reads
/// through this handle and takes what the file is from it, never from the path again.
/// On Windows a final link (a symbolic link or junction) is opened as itself, so it is no regular
/// file; there is no FIFO to wait on.
pub fn open_regular(path: &Path) -> std::io::Result<(File, std::fs::Metadata)> {
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW).open(path)?
    };
    #[cfg(windows)]
    let file = {
        use std::os::windows::fs::OpenOptionsExt;
        /// `FILE_FLAG_OPEN_REPARSE_POINT`.
        const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        std::fs::OpenOptions::new().read(true).custom_flags(OPEN_REPARSE_POINT).open(path)?
    };
    let md = file.metadata()?;
    if !md.is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a regular file"));
    }
    Ok((file, md))
}

/// The magic and a version this module reads: the check at every launch of a found file.
pub fn looks_like(file: &mut File) -> bool {
    let mut head = [0u8; 8];
    file.seek(SeekFrom::Start(0)).is_ok()
        && file.read_exact(&mut head).is_ok()
        && &head[..4] == b"GGUF"
        && matches!(u32::from_le_bytes([head[4], head[5], head[6], head[7]]), 2 | 3)
}

pub fn read_from<R: Read + Seek>(mut inner: R) -> Result<Header, Refused> {
    let len = inner.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
    inner.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let mut r = Bounded { inner: BufReader::with_capacity(64 << 10, inner), pos: 0, limit: len.min(MAX_HEADER) };
    if &r.bytes::<4>()? != b"GGUF" {
        return Err("magic".into());
    }
    let version = r.u32()?;
    if !matches!(version, 2 | 3) {
        return Err(format!("version {version}"));
    }
    let _tensors = r.u64()?;
    let kvs = r.u64()?;
    if kvs > MAX_KVS {
        return Err("too many keys".into());
    }
    let mut header = Header::default();
    // `<arch>.context_length` may come before `general.architecture`.
    let mut contexts: Vec<(String, u64)> = Vec::new();
    for _ in 0..kvs {
        let key_len = r.u64()?;
        if key_len > MAX_KEY {
            return Err("key too long".into());
        }
        let key = String::from_utf8(r.vec(key_len as usize)?).map_err(|_| "key not UTF-8".to_string())?;
        let ty = r.u32()?;
        if key == "tokenizer.chat_template" && ty == STRING {
            header.chat_template = true;
        }
        let keep = matches!(key.as_str(), "general.architecture" | "general.type" | "general.name" | "general.file_type" | "split.count")
            || (key.ends_with(".context_length") && contexts.len() < 8);
        match r.value(ty, keep)? {
            Value::Text(text) => match key.as_str() {
                "general.architecture" => header.architecture = Some(text),
                "general.type" => header.kind = Some(text),
                "general.name" => header.name = Some(text),
                _ => {}
            },
            Value::Int(n) => match key.as_str() {
                "general.file_type" => header.file_type = Some(n),
                "split.count" => header.split_count = Some(n),
                _ if key.ends_with(".context_length") => contexts.push((key, n)),
                _ => {}
            },
            Value::Skipped => {}
        }
    }
    if let Some(arch) = &header.architecture {
        let want = format!("{arch}.context_length");
        header.context_length = contexts.into_iter().find(|(k, _)| *k == want).map(|(_, n)| n);
    }
    Ok(header)
}

enum Value {
    Text(String),
    Int(u64),
    Skipped,
}

/// The bytes of one element of a fixed-size type.
fn fixed_size(ty: u32) -> Option<u64> {
    Some(match ty {
        0 | 1 | 7 => 1,
        2 | 3 => 2,
        4..=6 => 4,
        10..=12 => 8,
        _ => return None,
    })
}

/// A reader that goes no further than `limit` bytes into the file.
struct Bounded<R> {
    inner: BufReader<R>,
    pos: u64,
    limit: u64,
}

impl<R: Read + Seek> Bounded<R> {
    fn advance(&mut self, n: u64) -> Result<(), Refused> {
        self.pos = self.pos.checked_add(n).filter(|end| *end <= self.limit).ok_or_else(|| "past the header's bounds".to_string())?;
        Ok(())
    }

    fn bytes<const N: usize>(&mut self) -> Result<[u8; N], Refused> {
        self.advance(N as u64)?;
        let mut buf = [0u8; N];
        self.inner.read_exact(&mut buf).map_err(|e| e.to_string())?;
        Ok(buf)
    }

    /// At most `MAX_KEY` or `MAX_KEPT` bytes: the callers bound `n`.
    fn vec(&mut self, n: usize) -> Result<Vec<u8>, Refused> {
        self.advance(n as u64)?;
        let mut buf = vec![0u8; n];
        self.inner.read_exact(&mut buf).map_err(|e| e.to_string())?;
        Ok(buf)
    }

    fn skip(&mut self, n: u64) -> Result<(), Refused> {
        self.advance(n)?;
        // `n` is within `MAX_HEADER`, so it fits an i64.
        self.inner.seek_relative(n as i64).map_err(|e| e.to_string())
    }

    fn u32(&mut self) -> Result<u32, Refused> {
        self.bytes::<4>().map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Result<u64, Refused> {
        self.bytes::<8>().map(u64::from_le_bytes)
    }

    fn string(&mut self, keep: bool) -> Result<Value, Refused> {
        let len = self.u64()?;
        if keep && len <= MAX_KEPT {
            return Ok(Value::Text(String::from_utf8_lossy(&self.vec(len as usize)?).into_owned()));
        }
        self.skip(len).map(|()| Value::Skipped)
    }

    fn value(&mut self, ty: u32, keep: bool) -> Result<Value, Refused> {
        match ty {
            STRING => self.string(keep),
            ARRAY => {
                let elem = self.u32()?;
                let count = self.u64()?;
                match elem {
                    ARRAY => Err("nested array".into()),
                    STRING => {
                        // Every element is at least its length: more than fits is refused at once.
                        if count.checked_mul(8).is_none_or(|least| least > self.limit - self.pos) {
                            return Err("array past the header's bounds".into());
                        }
                        for _ in 0..count {
                            let len = self.u64()?;
                            self.skip(len)?;
                        }
                        Ok(Value::Skipped)
                    }
                    _ => {
                        let size = fixed_size(elem).ok_or_else(|| format!("type {elem}"))?;
                        self.skip(count.checked_mul(size).ok_or_else(|| "array too large".to_string())?)?;
                        Ok(Value::Skipped)
                    }
                }
            }
            _ => {
                let size = fixed_size(ty).ok_or_else(|| format!("type {ty}"))?;
                // Integers are kept (a negative one is not); floats and booleans never are.
                if !keep || matches!(ty, 6 | 7 | 12) {
                    return self.skip(size).map(|()| Value::Skipped);
                }
                let int = match ty {
                    0 => Some(self.bytes::<1>()?[0] as u64),
                    1 => u64::try_from(i8::from_le_bytes(self.bytes::<1>()?)).ok(),
                    2 => Some(u16::from_le_bytes(self.bytes::<2>()?) as u64),
                    3 => u64::try_from(i16::from_le_bytes(self.bytes::<2>()?)).ok(),
                    4 => Some(self.u32()? as u64),
                    5 => u64::try_from(i32::from_le_bytes(self.bytes::<4>()?)).ok(),
                    10 => Some(self.u64()?),
                    _ => u64::try_from(i64::from_le_bytes(self.bytes::<8>()?)).ok(),
                };
                Ok(int.map_or(Value::Skipped, Value::Int))
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Cursor;

    /// One value of a hand-made header.
    pub(crate) enum V<'a> {
        Str(&'a str),
        U32(u32),
        I32(i32),
        F32(f32),
        /// A string array of these.
        Strs(Vec<String>),
        /// An array of `count` elements of type `elem` with no element written: a header that
        /// claims more than it holds.
        Claimed(u32, u64),
        /// An array of arrays.
        Nested,
        /// A key–value of the raw bytes given, for a key too long.
        RawKey(usize),
    }

    fn put_str(out: &mut Vec<u8>, s: &[u8]) {
        out.extend((s.len() as u64).to_le_bytes());
        out.extend(s);
    }

    /// A GGUF header (version 3, no tensors) of `kvs`.
    pub(crate) fn write_gguf(kvs: &[(&str, V)]) -> Vec<u8> {
        let mut out = b"GGUF".to_vec();
        out.extend(3u32.to_le_bytes());
        out.extend(0u64.to_le_bytes());
        out.extend((kvs.len() as u64).to_le_bytes());
        for (key, value) in kvs {
            match value {
                V::RawKey(len) => put_str(&mut out, &vec![b'k'; *len]),
                _ => put_str(&mut out, key.as_bytes()),
            }
            match value {
                V::Str(s) => {
                    out.extend(STRING.to_le_bytes());
                    put_str(&mut out, s.as_bytes());
                }
                V::U32(n) => {
                    out.extend(4u32.to_le_bytes());
                    out.extend(n.to_le_bytes());
                }
                V::I32(n) => {
                    out.extend(5u32.to_le_bytes());
                    out.extend(n.to_le_bytes());
                }
                V::F32(n) => {
                    out.extend(6u32.to_le_bytes());
                    out.extend(n.to_le_bytes());
                }
                V::Strs(items) => {
                    out.extend(ARRAY.to_le_bytes());
                    out.extend(STRING.to_le_bytes());
                    out.extend((items.len() as u64).to_le_bytes());
                    for item in items {
                        put_str(&mut out, item.as_bytes());
                    }
                }
                V::Claimed(elem, count) => {
                    out.extend(ARRAY.to_le_bytes());
                    out.extend(elem.to_le_bytes());
                    out.extend(count.to_le_bytes());
                }
                V::Nested => {
                    out.extend(ARRAY.to_le_bytes());
                    out.extend(ARRAY.to_le_bytes());
                    out.extend(1u64.to_le_bytes());
                }
                V::RawKey(_) => {
                    out.extend(4u32.to_le_bytes());
                    out.extend(1u32.to_le_bytes());
                }
            }
        }
        out
    }

    /// A plain chat model's header: llama, Q4_K_M, with a chat template.
    pub(crate) fn model_kvs(ctx: u32) -> Vec<(&'static str, V<'static>)> {
        vec![
            ("general.architecture", V::Str("llama")),
            ("general.type", V::Str("model")),
            ("general.file_type", V::U32(15)),
            ("llama.context_length", V::U32(ctx)),
            ("tokenizer.chat_template", V::Str("{{ messages }}")),
        ]
    }

    fn parse(bytes: Vec<u8>) -> Result<Header, Refused> {
        read_from(Cursor::new(bytes))
    }

    #[test]
    fn the_kept_keys_are_read_and_the_rest_skipped() {
        let template = "{% for m in messages %}".repeat(2000);
        let tokens: Vec<String> = (0..50_000).map(|i| format!("tok{i}")).collect();
        let bytes = write_gguf(&[
            ("qwen3.context_length", V::U32(40960)),
            ("general.architecture", V::Str("qwen3")),
            ("general.name", V::Str("Qwen3 4B")),
            ("general.file_type", V::U32(15)),
            ("general.alignment", V::U32(32)),
            ("qwen3.rope.freq_base", V::F32(1e6)),
            ("llama.context_length", V::U32(1)),
            ("tokenizer.ggml.tokens", V::Strs(tokens)),
            ("tokenizer.chat_template", V::Str(&template)),
            ("split.count", V::I32(-1)),
        ]);
        let header = parse(bytes).unwrap();
        assert_eq!(header.architecture.as_deref(), Some("qwen3"));
        assert_eq!(header.name.as_deref(), Some("Qwen3 4B"));
        assert_eq!((header.file_type, header.quant()), (Some(15), Some("Q4_K_M")));
        assert_eq!(header.context_length, Some(40960), "the architecture's own, whichever came first");
        assert!(header.chat_template);
        assert_eq!(header.split_count, None, "a negative count is no count");
        assert_eq!(Header { file_type: Some(99), ..Header::default() }.quant(), Some("other"));
    }

    #[test]
    fn a_name_says_its_quantisation() {
        for (name, quant) in [
            ("Qwen4-35B-A3B-Q4_K_M.gguf", Some("Q4_K_M")),
            ("Qwen4-35B-A3B-UD-Q4_K_XL.gguf", Some("UD-Q4_K_XL")),
            ("UD-Q4_K_XL/Qwen4-35B-A3B-UD-Q4_K_XL-00001-of-00002.gguf", Some("UD-Q4_K_XL")),
            ("gemma-4-e4b-it-IQ4_XS.gguf", Some("IQ4_XS")),
            ("model_q8_0.gguf", Some("Q8_0")),
            ("Qwen4-35B-A3B-Q4_0-QAT-Pure-Q4_0.gguf", Some("Q4_0")),
            ("llama-3.2-3b-instruct-bf16.gguf", Some("BF16")),
            ("gpt-oss-20b-MXFP4.gguf", Some("MXFP4")),
            ("Qwen4-35B-A3B.gguf", None),
            ("sha256-0123abcd", None),
            ("qwen3-4b.gguf", None),
        ] {
            assert_eq!(quant_in_name(name).as_deref(), quant, "{name}");
        }
    }

    #[test]
    fn every_shape_outside_the_bounds_is_refused() {
        let ok = write_gguf(&model_kvs(4096));
        assert!(parse(ok.clone()).is_ok());
        let cases: Vec<(&str, Vec<u8>)> = vec![
            ("truncated", ok[..ok.len() - 3].to_vec()),
            ("only the magic", b"GGUF".to_vec()),
            ("2^40 bytes", write_gguf(&[("a", V::Claimed(0, 1 << 40))])),
            ("2^40 strings", write_gguf(&[("a", V::Claimed(STRING, 1 << 40))])),
            ("2^62 u64s, overflowing", write_gguf(&[("a", V::Claimed(10, 1 << 62))])),
            ("an unknown element type", write_gguf(&[("a", V::Claimed(13, 1))])),
            ("an oversized key", write_gguf(&[("", V::RawKey(257))])),
            ("a nested array", write_gguf(&[("a", V::Nested)])),
            ("wrong magic", [b"GGML".as_slice(), &ok[4..]].concat()),
            ("version 1", [b"GGUF".as_slice(), &1u32.to_le_bytes(), &ok[8..]].concat()),
            ("too many keys", [&ok[..16], &4097u64.to_le_bytes(), &ok[24..]].concat()),
        ];
        for (what, bytes) in cases {
            assert!(parse(bytes).is_err(), "{what}");
        }
        assert!(parse(write_gguf(&[("", V::RawKey(256))])).is_ok(), "a key of 256 bytes is still a key");
    }

    #[test]
    fn a_long_kept_string_is_skipped_not_loaded() {
        let long = "x".repeat(257);
        let header = parse(write_gguf(&[("general.name", V::Str(&long)), ("general.architecture", V::Str("gemma3"))])).unwrap();
        assert_eq!((header.name, header.architecture.as_deref()), (None, Some("gemma3")));
    }

    #[test]
    fn the_launch_check_reads_the_magic_and_version_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("m.gguf");
        let check = |p: &Path| open_regular(p).is_ok_and(|(mut f, _)| looks_like(&mut f));
        std::fs::write(&path, write_gguf(&[])).unwrap();
        assert!(check(&path));
        std::fs::write(&path, [b"GGUF".as_slice(), &1u32.to_le_bytes()].concat()).unwrap();
        assert!(!check(&path));
        std::fs::write(&path, b"GGU").unwrap();
        assert!(!check(&path));
        assert!(!check(&dir.path().join("missing")));
    }

    /// A FIFO where a file was is refused at once, not waited on; so is a link or a folder.
    #[cfg(unix)]
    #[test]
    fn only_a_regular_file_is_opened_and_a_fifo_does_not_block() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("m.gguf");
        let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        let path = fifo.clone();
        std::thread::spawn(move || tx.send(open_regular(&path).map(|_| ()).map_err(|e| e.kind())).unwrap());
        let opened = rx.recv_timeout(std::time::Duration::from_secs(2)).expect("no wait on a FIFO");
        assert_eq!(opened, Err(std::io::ErrorKind::InvalidInput));
        let file = dir.path().join("real.gguf");
        std::fs::write(&file, write_gguf(&[])).unwrap();
        std::os::unix::fs::symlink(&file, dir.path().join("link.gguf")).unwrap();
        assert!(open_regular(&dir.path().join("link.gguf")).is_err(), "not through a link");
        assert!(open_regular(dir.path()).is_err());
        assert!(open_regular(&file).is_ok());
    }
}
