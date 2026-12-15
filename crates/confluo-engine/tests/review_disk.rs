//! Review: the free-space question before a file is accepted.

/// `hand::receive` asks `free_space(dir)` before the person is asked, and creates the folder
/// only after the yes. A folder that does not exist yet must still say how much room there is
/// (the volume it will be on); `None` switches the "not enough space" refusal off, and on NTFS
/// the file is then made sparse, so the full disk shows only when it is full, hours later.
#[test]
fn review_a_folder_that_is_not_made_yet_still_has_free_space() {
    let base = tempfile::tempdir().unwrap();
    let there = confluo_engine::disk::free_space(base.path());
    assert!(there.is_some(), "the folder that exists answers");
    let later = base.path().join("not made yet").join("deeper");
    assert!(
        confluo_engine::disk::free_space(&later).is_some(),
        "no answer for a folder that will be made: the space check is skipped"
    );
}
