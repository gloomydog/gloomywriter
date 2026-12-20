//! Reading and writing documents without silently changing them:
//! character encoding and BOM, line endings, atomic saves, and change detection.

use std::{
    borrow::Cow,
    fs::{self, File, OpenOptions},
    hash::{Hash, Hasher},
    io::{self, Write},
    path::Path,
    time::SystemTime,
};

use encoding_rs::{Encoding, UTF_16BE, UTF_16LE, UTF_8};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Eol {
    Lf,
    CrLf,
    Cr,
}

impl Eol {
    pub fn label(self) -> &'static str {
        match self {
            Eol::Lf => "LF",
            Eol::CrLf => "CRLF",
            Eol::Cr => "CR",
        }
    }
    pub fn from_label(s: &str) -> Option<Self> {
        match s {
            "LF" => Some(Eol::Lf),
            "CRLF" => Some(Eol::CrLf),
            "CR" => Some(Eol::Cr),
            _ => None,
        }
    }
    fn native() -> Self {
        if cfg!(windows) { Eol::CrLf } else { Eol::Lf }
    }
}

/// How a document is stored on disk.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Format {
    pub encoding: &'static Encoding,
    pub bom: bool,
    pub eol: Eol,
}

impl Default for Format {
    fn default() -> Self {
        Self { encoding: UTF_8, bom: false, eol: Eol::native() }
    }
}

impl Format {
    pub fn label(&self) -> String {
        let mut s = self.encoding.name().to_owned();
        if self.bom {
            s.push_str(" BOM");
        }
        s
    }

    /// Accepts the labels shown in the UI ("UTF-8", "UTF-8 BOM", "Shift_JIS", ...).
    pub fn with_encoding_label(mut self, label: &str) -> Option<Self> {
        let (name, bom) = match label.strip_suffix(" BOM") {
            Some(n) => (n, true),
            None => (label, false),
        };
        let enc = Encoding::for_label(name.as_bytes())?;
        self.encoding = enc;
        // UTF-16 is only recognisable with a BOM; other encodings can't carry one.
        self.bom = bom || enc == UTF_16LE || enc == UTF_16BE;
        if enc != UTF_8 && enc != UTF_16LE && enc != UTF_16BE {
            self.bom = false;
        }
        Some(self)
    }
}

pub struct Decoded {
    /// Text with "\n" line endings.
    pub text: String,
    pub format: Format,
    /// Bytes that are invalid in the detected encoding were replaced (U+FFFD).
    pub lossy: bool,
}

/// Decode file contents: BOM, then strict UTF-8, then a statistical guess
/// (Shift_JIS, EUC-JP, ISO-2022-JP, windows-125x, ...).
pub fn decode(bytes: &[u8]) -> Decoded {
    let (encoding, bom_len) = match Encoding::for_bom(bytes) {
        Some((enc, len)) => (enc, len),
        None if std::str::from_utf8(bytes).is_ok() => (UTF_8, 0),
        None => {
            // A local text file can't run scripts, so ISO-2022-JP detection is safe here.
            let mut det = chardetng::EncodingDetector::new(chardetng::Iso2022JpDetection::Allow);
            det.feed(bytes, true);
            (det.guess(None, chardetng::Utf8Detection::Allow), 0)
        }
    };
    let (text, lossy) = encoding.decode_without_bom_handling(&bytes[bom_len..]);
    let eol = detect_eol(&text);
    // One copy at most: reuse the decoder's string when the line endings are already "\n".
    let converted = match convert_eol(&text, Eol::Lf) {
        Cow::Owned(s) => Some(s),
        Cow::Borrowed(_) => None,
    };
    Decoded {
        text: converted.unwrap_or_else(|| text.into_owned()),
        format: Format { encoding, bom: bom_len > 0, eol },
        lossy,
    }
}

/// The dominant line ending; files without line breaks get the platform default.
pub fn detect_eol(s: &str) -> Eol {
    let b = s.as_bytes();
    let (mut crlf, mut lf, mut cr) = (0usize, 0usize, 0usize);
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\r' if b.get(i + 1) == Some(&b'\n') => {
                crlf += 1;
                i += 1;
            }
            b'\r' => cr += 1,
            b'\n' => lf += 1,
            _ => {}
        }
        i += 1;
    }
    if crlf == 0 && lf == 0 && cr == 0 {
        Eol::native()
    } else if crlf >= lf && crlf >= cr {
        Eol::CrLf
    } else if cr > lf {
        Eol::Cr
    } else {
        Eol::Lf
    }
}

#[cfg(test)]
pub fn normalize_eol(s: &str) -> String {
    convert_eol(s, Eol::Lf).into_owned()
}

/// Every line break ("\r\n", "\r" or "\n") written as `eol`, in a single pass.
/// Borrows when nothing would change.
pub fn convert_eol(s: &str, eol: Eol) -> Cow<'_, str> {
    let (nl, unchanged) = match eol {
        Eol::Lf => ("\n", !s.contains('\r')),
        Eol::CrLf => ("\r\n", !s.contains(['\r', '\n'])),
        Eol::Cr => ("\r", !s.contains('\n')),
    };
    if unchanged {
        return Cow::Borrowed(s);
    }
    let b = s.as_bytes();
    let mut out = String::with_capacity(if eol == Eol::CrLf { s.len() + s.len() / 16 } else { s.len() });
    let mut start = 0;
    let mut i = 0;
    while i < b.len() {
        let len = match b[i] {
            b'\r' if b.get(i + 1) == Some(&b'\n') => 2,
            b'\r' | b'\n' => 1,
            _ => {
                i += 1;
                continue;
            }
        };
        out.push_str(&s[start..i]);
        out.push_str(nl);
        i += len;
        start = i;
    }
    out.push_str(&s[start..]);
    Cow::Owned(out)
}

/// Encode for writing. Err(n) = n characters can't be represented in the encoding.
pub fn encode(text: &str, f: &Format) -> Result<Vec<u8>, usize> {
    let text = convert_eol(text, f.eol);
    let enc = f.encoding;
    if enc == UTF_8 {
        if !f.bom {
            // No further copy when the line endings were converted.
            return Ok(text.into_owned().into_bytes());
        }
        let mut out = Vec::with_capacity(text.len() + 3);
        out.extend_from_slice(b"\xEF\xBB\xBF");
        out.extend_from_slice(text.as_bytes());
        return Ok(out);
    }
    if enc == UTF_16LE || enc == UTF_16BE {
        // encoding_rs has no UTF-16 encoder (per the Encoding Standard), so do it here.
        let le = enc == UTF_16LE;
        let mut out = Vec::with_capacity(text.len() * 2 + 2);
        if f.bom {
            out.extend_from_slice(if le { &[0xFF, 0xFE] } else { &[0xFE, 0xFF] });
        }
        for u in text.encode_utf16() {
            out.extend_from_slice(&if le { u.to_le_bytes() } else { u.to_be_bytes() });
        }
        return Ok(out);
    }
    let (bytes, _, had_errors) = enc.encode(&text);
    if had_errors {
        // Count the characters that could not be encoded.
        let mut bad = 0;
        let mut buf = [0u8; 4];
        for ch in text.chars() {
            let (b, _, e) = enc.encode(ch.encode_utf8(&mut buf));
            if e || b.is_empty() {
                bad += 1;
            }
        }
        return Err(bad.max(1));
    }
    Ok(bytes.into_owned())
}

/// Write via a temporary file in the same directory, fsync, then rename over the target,
/// so a crash or a full disk never leaves a half-written file. Permissions are kept.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_file(path, false, bytes)
}

/// The same, but only the user may read the file, whatever the umask.
pub fn atomic_write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_file(path, true, bytes)
}

fn write_file(path: &Path, private: bool, bytes: &[u8]) -> io::Result<()> {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.gloomywriter-{}.tmp", std::process::id()));
    let _ = fs::remove_file(&tmp);

    let result = (|| -> io::Result<()> {
        let old = fs::metadata(path).ok().filter(|_| !private).map(|m| m.permissions());
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        // Never readable by more users than the final file, not even while it is written.
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            opts.mode(if private { 0o600 } else { old.as_ref().map_or(0o666, |p| p.mode() & 0o777) });
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        if let Some(p) = old {
            let _ = fs::set_permissions(&tmp, p);
        }
        fs::rename(&tmp, path)?;
        #[cfg(unix)]
        if let Ok(d) = File::open(dir) {
            let _ = d.sync_all();
        }
        Ok(())
    })();

    match result {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            // A directory we can't create files in, but a writable file: write in place.
            if e.kind() == io::ErrorKind::PermissionDenied && path.exists() {
                let mut f = OpenOptions::new().write(true).truncate(true).open(path)?;
                f.write_all(bytes)?;
                f.sync_all()?;
                return Ok(());
            }
            Err(e)
        }
    }
}

/// What we last read from / wrote to disk, to notice changes made by other programs.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DiskState {
    mtime: Option<SystemTime>,
    len: u64,
    hash: u64,
}

pub fn content_hash(bytes: &[u8]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

impl DiskState {
    pub fn of(path: &Path, bytes: &[u8]) -> Self {
        let meta = fs::metadata(path).ok();
        Self {
            mtime: meta.as_ref().and_then(|m| m.modified().ok()),
            len: bytes.len() as u64,
            hash: content_hash(bytes),
        }
    }
}

pub enum DiskCheck {
    Unchanged,
    /// The content differs from what we last read or wrote.
    Changed,
    Missing,
}

/// Cheap when nothing happened (one stat). If size or mtime moved, the content is compared,
/// so a `touch` or an identical rewrite doesn't count as a change.
pub fn check(path: &Path, known: &mut DiskState) -> DiskCheck {
    let Ok(meta) = fs::metadata(path) else { return DiskCheck::Missing };
    let mtime = meta.modified().ok();
    if mtime == known.mtime && meta.len() == known.len {
        return DiskCheck::Unchanged;
    }
    match fs::read(path) {
        Ok(bytes) if content_hash(&bytes) == known.hash => {
            known.mtime = mtime;
            known.len = bytes.len() as u64;
            DiskCheck::Unchanged
        }
        Ok(_) => DiskCheck::Changed,
        Err(_) => DiskCheck::Missing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use encoding_rs::{EUC_JP, SHIFT_JIS};

    #[test]
    fn utf8_roundtrip_with_crlf_and_bom() {
        let src = b"\xEF\xBB\xBFline1\r\nline2\r\n";
        let d = decode(src);
        assert_eq!(d.text, "line1\nline2\n");
        assert_eq!(d.format, Format { encoding: UTF_8, bom: true, eol: Eol::CrLf });
        assert_eq!(encode(&d.text, &d.format).unwrap(), src);
    }

    #[test]
    fn shift_jis_detected_and_preserved() {
        let text = "日本語のテキストです。\r\n二行目もあります。半角カナもｱｲｳ。\r\n";
        let (bytes, _, _) = SHIFT_JIS.encode(text);
        let d = decode(&bytes);
        assert_eq!(d.format.encoding, SHIFT_JIS);
        assert_eq!(d.format.eol, Eol::CrLf);
        assert!(!d.lossy);
        assert_eq!(encode(&d.text, &d.format).unwrap(), bytes.into_owned());
    }

    #[test]
    fn euc_jp_detected() {
        let text = "これはEUC-JPで書かれた文書です。漢字とひらがなを含みます。\n";
        let (bytes, _, _) = EUC_JP.encode(text);
        let d = decode(&bytes);
        assert_eq!(d.format.encoding, EUC_JP);
        assert_eq!(d.text, text);
    }

    #[test]
    fn utf16_with_bom() {
        let mut bytes = vec![0xFF, 0xFE];
        for u in "héllo\n世界".encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        let d = decode(&bytes);
        assert_eq!(d.format.encoding, UTF_16LE);
        assert_eq!(d.text, "héllo\n世界");
        let f = Format { eol: Eol::Lf, ..d.format };
        assert_eq!(encode(&d.text, &f).unwrap(), bytes);
    }

    #[test]
    fn unmappable_characters_are_reported() {
        let f = Format { encoding: SHIFT_JIS, bom: false, eol: Eol::Lf };
        assert_eq!(encode("abc 😀 é", &f), Err(2));
    }

    #[test]
    fn eol_detection() {
        assert_eq!(detect_eol("a\nb\r\nc\n"), Eol::Lf);
        assert_eq!(detect_eol("a\r\nb\r\n"), Eol::CrLf);
        assert_eq!(detect_eol("a\rb\r"), Eol::Cr);
        assert_eq!(normalize_eol("a\r\nb\rc\n"), "a\nb\nc\n");
    }

    #[test]
    fn eol_conversion() {
        assert!(matches!(convert_eol("a\nb", Eol::Lf), Cow::Borrowed(_)));
        assert!(matches!(convert_eol("a\rb", Eol::Cr), Cow::Borrowed(_)));
        assert!(matches!(convert_eol("ab", Eol::CrLf), Cow::Borrowed(_)));
        assert_eq!(convert_eol("a\r\nb\rc\nd", Eol::Lf), "a\nb\nc\nd");
        assert_eq!(convert_eol("a\r\nb\rc\nd\n", Eol::CrLf), "a\r\nb\r\nc\r\nd\r\n");
        assert_eq!(convert_eol("a\r\nb\rc\n", Eol::Cr), "a\rb\rc\r");
        assert_eq!(convert_eol("\r\n\r\n日本\r", Eol::Lf), "\n\n日本\n");
        let f = Format { encoding: UTF_8, bom: false, eol: Eol::CrLf };
        assert_eq!(encode("x\ny\n", &f).unwrap(), b"x\r\ny\r\n");
    }

    #[test]
    fn encoding_labels() {
        let f = Format::default().with_encoding_label("Shift_JIS").unwrap();
        assert_eq!(f.encoding, SHIFT_JIS);
        assert!(!f.bom);
        let f = Format::default().with_encoding_label("UTF-8 BOM").unwrap();
        assert!(f.bom && f.encoding == UTF_8);
        assert_eq!(f.label(), "UTF-8 BOM");
    }

    #[cfg(unix)]
    #[test]
    fn permissions() {
        use std::os::unix::fs::PermissionsExt;
        let p = std::env::temp_dir().join(format!("gloomywriter-gui-mode-{}", std::process::id()));
        let mode = || fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        atomic_write(&p, b"one").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o640)).unwrap();
        atomic_write(&p, b"two").unwrap();
        assert_eq!(mode(), 0o640);
        atomic_write_private(&p, b"three").unwrap();
        assert_eq!(mode(), 0o600);
        fs::remove_file(&p).unwrap();
    }

    #[test]
    fn atomic_write_and_change_detection() {
        let dir = std::env::temp_dir().join(format!("gloomywriter-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.md");
        atomic_write(&p, b"one").unwrap();
        let mut known = DiskState::of(&p, b"one");
        assert!(matches!(check(&p, &mut known), DiskCheck::Unchanged));
        // identical rewrite (new mtime, same content) is not a change
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&p, b"one").unwrap();
        assert!(matches!(check(&p, &mut known), DiskCheck::Unchanged));
        fs::write(&p, b"two!").unwrap();
        assert!(matches!(check(&p, &mut known), DiskCheck::Changed));
        atomic_write(&p, b"three").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"three");
        let leftovers: Vec<_> = fs::read_dir(&dir).unwrap().filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp")).collect();
        assert!(leftovers.is_empty());
        fs::remove_file(&p).unwrap();
        assert!(matches!(check(&p, &mut known), DiskCheck::Missing));
        let _ = fs::remove_dir_all(&dir);
    }
}
