//! The set's count of a folder for Properties: sizes from the index, never the space on disk.

use super::*;

/// #1995: the index has each file's size and nothing of what is stored for it, so a count that
/// asks for the space on disk (a cluster size) isn't answered from it: a compressed file would show
/// as whole clusters of its full size. A count of sizes alone still is.
#[test]
#[cfg_attr(not(windows), ignore = "written with Windows paths")]
fn the_space_on_disk_is_not_counted_from_the_index() {
    let (_, cache, _tmp) = temp_cache("set-usage");
    let me = Path::new(r"C:\Users\me");
    let fs = FakeFs::new();
    // 68,000 bytes, NTFS compressed.
    fs.insert_dir(
        me.join("docs"),
        vec![Entry::new(
            "a.txt",
            EntryKind::File,
            68_000,
            None,
            0x20 | 0x800,
        )],
    );
    let journal = FakeJournal::new(3);
    let set = IndexSet::start(
        Arc::clone(&fs) as Arc<dyn Fs>,
        journal_opts(&cache, &journal),
        || {},
    );
    let cancel = AtomicBool::new(false);
    let count = |cluster| set.usage_below(me, cluster, None, &cancel, &mut |_| {});
    wait("journal caught up", || count(0).is_some());
    let sizes = count(0).expect("sizes come from the index");
    assert_eq!(sizes.usage.bytes, 68_000);
    assert_eq!(count(4096), None, "the space on disk is walked or read");
}
