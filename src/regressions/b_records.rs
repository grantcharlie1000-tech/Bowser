use proptest::prelude::*;
use std::{fs, path::PathBuf, sync::atomic::{AtomicU64, Ordering}};
use crate::extensions::{read_records, write_records, ExtensionError, Record};

static N: AtomicU64 = AtomicU64::new(0);
fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bowser-prop-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}
fn record(n: u64) -> Record {
    Record { id: format!("ext-{n:016x}"), enabled: n % 2 == 0, name: format!("Name{n}"), version: "1.0".into() }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]
    /// 8bb9e7245 Fail closed on existing extension-record temp files and reparse entries:
    /// write_records never opens, overwrites or deletes an entry that already sits at its temporary
    /// path (file or directory, any content). It fails with Io and the live records file is untouched.
    #[test]
    fn b_record_write_keeps_preexisting_temporary_entry(
        existing in proptest::collection::vec(any::<u8>(), 0..64),
        as_dir in any::<bool>(),
        n_before in 0u64..3,
        n_new in 0u64..3,
    ) {
        let root = scratch("records");
        let records_file = root.join("extensions.txt");
        let before: Vec<Record> = (0..n_before).map(record).collect();
        write_records(&records_file, &before).unwrap();
        let live_bytes = fs::read(&records_file).unwrap();
        // Same name the production code derives: <records file>.tmp-<pid>
        let temporary = PathBuf::from(format!("{}.tmp-{}", records_file.display(), std::process::id()));
        if as_dir {
            fs::create_dir(&temporary).unwrap();
            fs::write(temporary.join("keep"), &existing).unwrap();
        } else {
            fs::write(&temporary, &existing).unwrap();
        }
        let new: Vec<Record> = (10..10 + n_new).map(record).collect();
        let result = write_records(&records_file, &new);
        prop_assert_eq!(result, Err(ExtensionError::Io));
        prop_assert_eq!(fs::read(&records_file).unwrap(), live_bytes);
        prop_assert_eq!(read_records(&records_file).unwrap(), before);
        if as_dir {
            prop_assert_eq!(fs::read(temporary.join("keep")).unwrap(), existing);
        } else {
            prop_assert_eq!(fs::read(&temporary).unwrap(), existing);
        }
        let _ = fs::remove_dir_all(&root);
    }
}
