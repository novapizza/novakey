//! licenses.rs
//! The notices of everything NovaKey is built from. They are inside the exe,
//! because an update from within the app replaces only the exe.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const FILES: [(&str, &str); 3] = [
    ("THIRD-PARTY-NOTICES.txt", include_str!("../THIRD-PARTY-NOTICES.txt")),
    ("RUST-LIBRARY-NOTICES.html", include_str!("../RUST-LIBRARY-NOTICES.html")),
    ("LANGUAGE-DATA-NOTICES.txt", include_str!("../../mixed/THIRD-PARTY-NOTICES.txt")),
];

/// `%LOCALAPPDATA%\NovaKey\licenses`
fn folder() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("NovaKey").join("licenses"))
}

fn write_to(folder: &Path) -> io::Result<()> {
    fs::create_dir_all(folder)?;
    FILES.iter().try_for_each(|(name, text)| fs::write(folder.join(name), text))
}

/// Write the notices to a folder and show it in Explorer, on a thread of its own.
/// `failed` gets a sentence for the user.
pub fn show(failed: impl FnOnce(&str) + Send + 'static) {
    std::thread::spawn(move || {
        let Some(folder) = folder().filter(|f| write_to(f).is_ok()) else {
            return failed("The license files could not be saved.");
        };
        let path = HSTRING::from(folder.as_os_str());
        let opened = unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            ShellExecuteW(HWND::default(), w!("explore"), &path, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL)
        };
        // Its way of saying that it worked.
        if opened.0 as isize <= 32 {
            failed(&format!("The license files are in {}", folder.display()));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pairs::tests::TempAppData;

    #[test]
    fn every_notice_is_there() {
        let data = TempAppData::new("licenses");
        let folder = data.app_dir().join("licenses");
        write_to(&folder).unwrap();
        write_to(&folder).unwrap(); // again, over the old ones
        for (file, part) in [
            ("THIRD-PARTY-NOTICES.txt", "zopfli"),
            ("RUST-LIBRARY-NOTICES.html", "The Rust Project Developers"),
            ("LANGUAGE-DATA-NOTICES.txt", "Nara Institute of Science"),
            ("LANGUAGE-DATA-NOTICES.txt", "https://tatoeba.org"),
        ] {
            assert!(fs::read_to_string(folder.join(file)).unwrap().contains(part), "{file}: {part}");
        }
    }
}
