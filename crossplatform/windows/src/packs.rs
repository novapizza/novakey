//! packs.rs
//! The language data the Japanese pairs need: is it installed, and if not,
//! download, check and install it. Only data is ever downloaded, never code.
//!
//! packs/packs.txt pins each pack's version, size and SHA-256 and is built into
//! the exe, so it does not matter whether the server can be trusted. Blocking:
//! never call this on the hook or window thread.

use std::cell::Cell;
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::updater;

/// Where the packs are, as `<name>-<version>.zip`.
const BASE_URL: &str = "https://pub-7caaa511a0944e589f8c9a3382975fbd.r2.dev/packs";
/// Another place to get them from, for testing.
const URL_VARIABLE: &str = "NOVAKEY_PACKS_URL";
/// Written by packs/build_packs.py.
const PINS: &str = include_str!("../../packs/packs.txt");
/// A version folder with data built on this PC (see tests/install_packs.ps1).
/// Used only while the pinned version is not installed.
const LOCAL: &str = "local";
/// No file in a pack is near this size.
const MAX_FILE: u64 = 200 << 20;

#[derive(Clone, Debug)]
pub struct Pack {
    name: String,
    version: u32,
    size: u64,
    sha256: String,
    files: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Problem {
    /// The user chose something else meanwhile.
    Cancelled,
    /// A sentence for the user.
    Failed(String),
}

/// How an install tells how far it is, and learns that it is no longer wanted.
pub struct Watch<'a> {
    /// Called with percent done.
    pub progress: &'a dyn Fn(u32),
    pub cancelled: &'a dyn Fn() -> bool,
}

pub fn base_url() -> String {
    std::env::var(URL_VARIABLE).unwrap_or_else(|_| BASE_URL.into())
}

impl Pack {
    /// The pinned pack called `name`; `files` are what the engine reads from it.
    pub fn pinned(name: &str, files: &[&str]) -> Pack {
        let pin = PINS.lines().map(|l| l.split(' ').collect::<Vec<_>>()).find(|f| f[0] == name);
        let Some(&[_, version, size, sha256]) = pin.as_deref() else {
            panic!("no pack {name} in packs.txt");
        };
        Pack {
            name: name.into(),
            version: version.parse().expect("version in packs.txt"),
            size: size.parse().expect("size in packs.txt"),
            sha256: sha256.into(),
            files: files.iter().map(|f| f.to_string()).collect(),
        }
    }

    fn folder(&self, packs: &Path) -> PathBuf {
        packs.join(&self.name)
    }

    /// Where the pinned version is, or goes.
    pub fn target(&self, packs: &Path) -> PathBuf {
        self.folder(packs).join(self.version.to_string())
    }

    /// The installed pack, if it has every file.
    pub fn find(&self, packs: &Path) -> Option<PathBuf> {
        [self.target(packs), self.folder(packs).join(LOCAL)]
            .into_iter()
            .find(|dir| self.files.iter().all(|f| dir.join(f).is_file()))
    }

    /// Delete the installed pinned version, to get it again. False if there is
    /// none, so that data built on this PC is never deleted.
    pub fn remove(&self, packs: &Path) -> bool {
        fs::remove_dir_all(self.target(packs)).is_ok()
    }

    fn download(&self, base_url: &str, step: &dyn Fn(u64) -> bool) -> Result<Vec<u8>, Problem> {
        let url = format!("{base_url}/{}-{}.zip", self.name, self.version);
        let mut data = Vec::with_capacity(self.size as usize);
        let mut stopped = false;
        let status = updater::http_get(&url, &mut |chunk| {
            data.extend_from_slice(chunk);
            stopped = !step(data.len() as u64);
            // More than the pinned size can only be something else.
            !stopped && data.len() as u64 <= self.size
        });
        if stopped {
            return Err(Problem::Cancelled);
        }
        let why = match status {
            Some(200) if self.is_genuine(&data) => return Ok(data),
            Some(200) => "The download was damaged. Please try again.",
            Some(_) => "The download is not available right now. Please try again later.",
            None if data.len() as u64 > self.size => "The download was damaged. Please try again.",
            None => "The download failed. Check your internet connection, then try again.",
        };
        Err(Problem::Failed(why.into()))
    }

    fn is_genuine(&self, data: &[u8]) -> bool {
        data.len() as u64 == self.size
            && updater::sha256_of(data).is_some_and(|hash| hash.eq_ignore_ascii_case(&self.sha256))
    }

    /// Unpack a checked zip. The folder gets its name last, so a pack that is
    /// there is complete even if the PC was switched off meanwhile.
    fn unpack(&self, zip: &[u8], packs: &Path) -> std::io::Result<()> {
        let folder = self.folder(packs);
        let partial = folder.join("partial");
        let _ = fs::remove_dir_all(&partial);
        let unpack = || {
            let mut archive = zip::ZipArchive::new(Cursor::new(zip))?;
            // Only files we know by name, so no path in the zip is ever used.
            for name in self.files.iter().map(String::as_str).chain(["NOTICES.txt"]) {
                let mut data = Vec::new();
                archive.by_name(name)?.take(MAX_FILE).read_to_end(&mut data)?;
                let path = partial.join(name);
                fs::create_dir_all(path.parent().unwrap_or(&partial))?;
                fs::write(path, data)?;
            }
            let target = self.target(packs);
            if target.exists() {
                fs::remove_dir_all(&target)?; // incomplete, or we would not be here
            }
            rename(&partial, &target)
        };
        let result = unpack();
        if result.is_err() {
            let _ = fs::remove_dir_all(&partial);
        }
        result
    }

    /// Delete the versions this one replaced.
    fn remove_others(&self, packs: &Path) {
        for entry in fs::read_dir(self.folder(packs)).into_iter().flatten().flatten() {
            let version = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok());
            if version.is_some_and(|v| v != self.version) {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }
}

/// A virus scanner may still be reading the new files, which blocks a rename.
fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    for _ in 0..20 {
        if fs::rename(from, to).is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    fs::rename(from, to)
}

/// Install those of `wanted` that are missing.
pub fn install_missing(wanted: &[Pack], packs: &Path, base_url: &str, watch: &Watch) -> Result<(), Problem> {
    let missing: Vec<&Pack> = wanted.iter().filter(|p| p.find(packs).is_none()).collect();
    let total: u64 = missing.iter().map(|p| p.size).sum::<u64>().max(1);
    let (mut before, shown) = (0, Cell::new(None));
    for pack in missing {
        let step = |bytes: u64| {
            let percent = ((before + bytes) * 100 / total).min(100) as u32;
            if shown.replace(Some(percent)) != Some(percent) {
                (watch.progress)(percent);
            }
            !(watch.cancelled)()
        };
        if !step(0) {
            return Err(Problem::Cancelled);
        }
        let zip = pack.download(base_url, &step)?;
        pack.unpack(&zip, packs)
            .map_err(|e| Problem::Failed(format!("It could not be saved in {}.\n\n{e}", packs.display())))?;
        pack.remove_others(packs);
        before += pack.size;
    }
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::pairs::tests::TempAppData;
    use std::cell::RefCell;
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    /// A web server on this PC. `answer` gets the path and returns the status,
    /// the length to announce and the body.
    pub struct Server {
        pub url: String,
        pub hits: Arc<AtomicU32>,
    }

    pub fn serve(answer: impl Fn(&str) -> (u32, usize, Vec<u8>) + Send + 'static) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicU32::new(0));
        let count = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut request = Vec::new();
                let mut buf = [0; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match stream.read(&mut buf) {
                        Ok(n) if n > 0 => request.extend_from_slice(&buf[..n]),
                        _ => break,
                    }
                }
                count.fetch_add(1, Ordering::SeqCst);
                let request = String::from_utf8_lossy(&request).into_owned();
                let (status, length, body) = answer(request.split(' ').nth(1).unwrap_or(""));
                let head = format!("HTTP/1.1 {status} X\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n");
                let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(&body));
            }
        });
        Server { url, hits }
    }

    fn zip_of(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data) in files {
            z.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(data).unwrap();
        }
        z.finish().unwrap().into_inner()
    }

    fn small_pack(version: u32) -> (Pack, Vec<u8>) {
        let noise: Vec<u8> = (0..300_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
        let zip = zip_of(&[("NOTICES.txt", b"thanks"), ("a.bin", &noise), ("sub/b.txt", b"b"), ("../evil.txt", b"x")]);
        let pack = Pack {
            name: "test".into(),
            version,
            size: zip.len() as u64,
            sha256: updater::sha256_of(&zip).unwrap(),
            files: vec!["a.bin".into(), "sub/b.txt".into()],
        };
        (pack, zip)
    }

    fn install(pack: &Pack, packs: &Path, url: &str) -> Result<(), Problem> {
        install_missing(std::slice::from_ref(pack), packs, url, &Watch { progress: &|_| (), cancelled: &|| false })
    }

    fn failed(result: Result<(), Problem>, part: &str) {
        match result {
            Err(Problem::Failed(why)) => assert!(why.contains(part), "{why}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn installs_once_and_replaces_the_old_version() {
        let data = TempAppData::new("pack-install");
        let packs = data.app_dir().join("packs");
        let (pack, zip) = small_pack(2);
        for other in ["1", LOCAL] {
            fs::create_dir_all(packs.join("test").join(other)).unwrap();
        }
        // What an install that was cut short leaves behind.
        fs::create_dir_all(packs.join("test/partial")).unwrap();
        fs::create_dir_all(packs.join("test/2")).unwrap();
        fs::write(packs.join("test/2/a.bin"), "half").unwrap();
        let server = serve(move |path| {
            assert_eq!(path, "/test-2.zip");
            (200, zip.len(), zip.clone())
        });

        let seen = RefCell::new(Vec::new());
        let watch = Watch { progress: &|p| seen.borrow_mut().push(p), cancelled: &|| false };
        assert!(pack.find(&packs).is_none());
        install_missing(std::slice::from_ref(&pack), &packs, &server.url, &watch).unwrap();
        assert_eq!(pack.find(&packs), Some(packs.join("test/2")));
        assert_eq!(fs::read(packs.join("test/2/a.bin")).unwrap().len(), 300_000);
        assert_eq!(fs::read_to_string(packs.join("test/2/NOTICES.txt")).unwrap(), "thanks");
        let mut left: Vec<_> = fs::read_dir(packs.join("test")).unwrap().map(|e| e.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, ["2", LOCAL]);
        assert!(!packs.join("test/evil.txt").exists() && !packs.join("evil.txt").exists());
        let seen = seen.into_inner();
        assert!(seen.first() == Some(&0) && seen.last() == Some(&100) && seen.is_sorted(), "{seen:?}");

        install(&pack, &packs, &server.url).unwrap();
        assert_eq!(server.hits.load(Ordering::SeqCst), 1, "installed already");
    }

    #[test]
    fn a_bad_download_installs_nothing() {
        let data = TempAppData::new("pack-bad");
        let packs = data.app_dir().join("packs");
        let (pack, zip) = small_pack(1);
        let mut changed = zip.clone();
        changed[1000] ^= 1;
        let longer = [zip.clone(), vec![0; 5_000_000]].concat();
        let half = zip[..zip.len() / 2].to_vec();
        for (status, length, body, why) in [
            (404, 5, b"sorry".to_vec(), "not available"),
            (200, changed.len(), changed, "damaged"),
            (200, half.len(), half.clone(), "damaged"),
            (200, longer.len(), longer, "damaged"),
            (200, zip.len(), half, ""), // the connection broke
        ] {
            let server = serve(move |_| (status, length, body.clone()));
            failed(install(&pack, &packs, &server.url), why);
            assert!(pack.find(&packs).is_none() && !packs.join("test").exists());
        }
        // Nobody answers: this port was free a moment ago.
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        failed(install(&pack, &packs, &format!("http://127.0.0.1:{port}")), "internet connection");
    }

    #[test]
    fn choosing_something_else_stops_the_download() {
        let data = TempAppData::new("pack-cancel");
        let packs = data.app_dir().join("packs");
        let (pack, zip) = small_pack(1);
        let server = serve(move |_| (200, zip.len(), zip.clone()));
        let percent = Cell::new(0);
        let watch = Watch { progress: &|p| percent.set(p), cancelled: &|| percent.get() > 0 };
        let result = install_missing(std::slice::from_ref(&pack), &packs, &server.url, &watch);
        assert_eq!(result, Err(Problem::Cancelled));
        assert!(!packs.join("test").exists());
    }

    /// Unencrypted downloads are for tests on this PC only.
    #[test]
    fn http_is_refused_elsewhere() {
        assert_eq!(updater::http_get("http://example.invalid/x", &mut |_| true), None);
        assert!(updater::needs_encryption("http", "example.com"));
        assert!(updater::needs_encryption("http", "127.0.0.1.example.com"));
        assert!(updater::needs_encryption("https", "127.0.0.1"));
        assert!(!updater::needs_encryption("http", "127.0.0.1"));
        assert!(BASE_URL.starts_with("https://"));
    }
}
