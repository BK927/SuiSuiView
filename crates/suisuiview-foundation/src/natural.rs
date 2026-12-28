use std::cmp::Ordering;

pub fn cmp_natural(a: &str, b: &str) -> Ordering {
    let left = a.as_bytes();
    let right = b.as_bytes();
    let mut i = 0;
    let mut j = 0;

    while i < left.len() && j < right.len() {
        let ca = left[i];
        let cb = right[j];

        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let (next_i, sig_a) = read_number(left, i);
            let (next_j, sig_b) = read_number(right, j);

            match sig_a.len().cmp(&sig_b.len()).then_with(|| sig_a.cmp(sig_b)) {
                Ordering::Equal => {
                    i = next_i;
                    j = next_j;
                }
                other => return other,
            }
        } else {
            let la = ca.to_ascii_lowercase();
            let lb = cb.to_ascii_lowercase();
            match la.cmp(&lb) {
                Ordering::Equal => {
                    i += 1;
                    j += 1;
                }
                other => return other,
            }
        }
    }

    (left.len() - i)
        .cmp(&(right.len() - j))
        .then_with(|| left.len().cmp(&right.len()))
        .then_with(|| a.cmp(b))
}

/// Compares `/`-separated paths one component at a time, so a folder comes
/// before one whose name continues it ("Chapter 1", then "Chapter 1.5").
/// Over the whole text, '/' would sort after ' ', '(', '-' and '.'.
pub fn cmp_natural_path(a: &str, b: &str) -> Ordering {
    let mut left = a.split('/');
    let mut right = b.split('/');
    loop {
        match (left.next(), right.next()) {
            (Some(a), Some(b)) => match cmp_natural(a, b) {
                Ordering::Equal => {}
                other => return other,
            },
            (a, b) => return a.is_some().cmp(&b.is_some()),
        }
    }
}

fn read_number(bytes: &[u8], mut index: usize) -> (usize, &[u8]) {
    while index < bytes.len() && bytes[index] == b'0' {
        index += 1;
    }
    let sig_start = index;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    (index, &bytes[sig_start..index])
}

#[cfg(test)]
mod tests {
    use super::{cmp_natural, cmp_natural_path};
    use std::cmp::Ordering;

    #[test]
    fn folders_sort_before_folders_whose_name_continues_theirs() {
        let sorted = [
            // One folder's pages stay together even when only the zero
            // padding of the folder names differs.
            "ch1/1.jpg",
            "ch1/2.jpg",
            "ch01/1.jpg",
            "ch01/2.jpg",
            "Chapter 1/001.jpg",
            "Chapter 1/2.jpg",
            "Chapter 1/10.jpg",
            "Chapter 1 (omake)/001.jpg",
            "Chapter 1 Extra/001.jpg",
            "Chapter 1-2/001.jpg",
            "Chapter 1.5/001.jpg",
            "Chapter 2/001.jpg",
        ];
        let mut paths = sorted.to_vec();
        paths.reverse();

        paths.sort_by(|a, b| cmp_natural_path(a, b));

        assert_eq!(paths, sorted);
        assert_eq!(cmp_natural_path("a", "a/b"), Ordering::Less);
        assert_eq!(cmp_natural_path("a/b", "a/b"), Ordering::Equal);
    }

    #[test]
    fn sorts_comic_page_numbers_naturally() {
        let mut pages = vec![
            "page-10.jpg".to_owned(),
            "page-2.jpg".to_owned(),
            "page-001.jpg".to_owned(),
            "page-1.jpg".to_owned(),
        ];

        pages.sort_by(|a, b| cmp_natural(a, b));

        assert_eq!(
            pages,
            vec![
                "page-1.jpg".to_owned(),
                "page-001.jpg".to_owned(),
                "page-2.jpg".to_owned(),
                "page-10.jpg".to_owned(),
            ]
        );
    }

    #[test]
    fn satisfies_strict_weak_ordering_with_mixed_zero_padding_and_suffixes() {
        let samples = [
            "",
            "0",
            "00",
            "001",
            "01",
            "1",
            "01b",
            "1a",
            "1b",
            "1c",
            "001a",
            "01a",
            "page-1",
            "page-01",
            "page-001",
            "page-1a",
            "page-01a",
            "999999999999999999999999999999999999999999",
            "1000000000000000000000000000000000000000000",
        ];

        for a in samples {
            assert_eq!(cmp_natural(a, a), Ordering::Equal, "reflexive: {a:?}");
            for b in samples {
                let ab = cmp_natural(a, b);
                let ba = cmp_natural(b, a);
                assert_eq!(ab, ba.reverse(), "antisymmetric: {a:?} vs {b:?}");
                for c in samples {
                    let bc = cmp_natural(b, c);
                    let ac = cmp_natural(a, c);
                    if ab == Ordering::Less && bc == Ordering::Less {
                        assert_eq!(ac, Ordering::Less, "transitive <: {a:?}, {b:?}, {c:?}");
                    }
                    if ab == Ordering::Equal && bc == Ordering::Equal {
                        assert_eq!(ac, Ordering::Equal, "transitive ==: {a:?}, {b:?}, {c:?}");
                    }
                }
            }
        }

        let mut cycle_case = vec!["01b", "1c", "001"];
        cycle_case.sort_by(|a, b| cmp_natural(a, b));
        assert_eq!(cycle_case, vec!["001", "01b", "1c"]);
    }
}
