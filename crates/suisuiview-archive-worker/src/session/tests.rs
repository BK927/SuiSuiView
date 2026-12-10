use super::{entry_size, is_dir, is_link, Reader};
use crate::ffi;
use crate::scan;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

type Listing = Vec<(String, Option<u64>, bool, bool)>;

/// The committed fixtures, or every `.rar` in `RAR_CROSS_CHECK_DIR` (for
/// checking against libarchive's whole test corpus by hand).
fn fixtures() -> Vec<PathBuf> {
    let dir = std::env::var_os("RAR_CROSS_CHECK_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures"));
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "rar"))
        .collect();
    paths.sort();
    paths
}

/// libarchive's own listing, as (name, size unless a link, dir, link), and
/// whether it reached the end without an error.
fn libarchive_listing(path: &Path) -> (Listing, bool) {
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    let Ok(reader) = Reader::open(&wide) else {
        return (Vec::new(), false);
    };
    let mut listed = Vec::new();
    loop {
        let mut entry = std::ptr::null_mut();
        // SAFETY: `reader.archive` is live; libarchive fills `entry`.
        let status = unsafe { ffi::archive_read_next_header(reader.archive, &mut entry) };
        if status == ffi::ARCHIVE_EOF {
            return (listed, true);
        }
        if status < ffi::ARCHIVE_WARN {
            return (listed, false);
        }
        listed.push((
            ffi::entry_name(entry).unwrap_or_default(),
            entry_size(entry),
            is_dir(entry),
            is_link(entry),
        ));
    }
}

/// The header walk lists RAR5 archives itself instead of libarchive, so the
/// two must agree: exactly, when both read the whole archive; on what both
/// list, when either stops at damage (entries only the walk lists then fail
/// when read, with libarchive's error).
#[test]
fn rar5_header_walk_matches_libarchive_listing() {
    let mut checked = 0;
    for path in fixtures() {
        let mut file = std::fs::File::open(&path).unwrap();
        let Ok(scanned) = scan::scan(&mut file) else {
            continue;
        };
        if scanned.version != 5 || scanned.headers_encrypted || scanned.volume {
            continue;
        }
        let (mut expected, clean) = libarchive_listing(&path);
        let walked: Listing = scanned
            .files
            .iter()
            .map(|file| {
                let size = (!file.link).then_some(file.size);
                (
                    file.name.clone().unwrap_or_default(),
                    size,
                    file.dir,
                    file.link,
                )
            })
            .collect();
        // Links carry no data; libarchive leaves some redirection kinds
        // (file copies) unmarked, so they are compared by name only.
        for (expected, walked) in expected.iter_mut().zip(&walked) {
            if walked.3 {
                expected.1 = None;
                expected.3 = true;
            }
        }
        if clean && scanned.damaged.is_none() {
            assert_eq!(walked, expected, "{}", path.display());
        } else {
            let both = walked.len().min(expected.len());
            assert_eq!(walked[..both], expected[..both], "{}", path.display());
        }
        checked += 1;
    }
    assert!(checked > 0);
}
