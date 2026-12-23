//! D14 checkpoint status validation tests.

use super::validate_checkpoint_truncate_status;

#[test]
fn v2_d14_checkpoint_truncate_requires_completed_zero_status() {
    validate_checkpoint_truncate_status("baseline final", (0, 0, 0))
        .expect("a completed truncate checkpoint has no pending frames");

    let busy_error = validate_checkpoint_truncate_status("baseline final", (1, 0, 0))
        .expect_err("busy checkpoint must not be accepted");
    assert_eq!(
        busy_error,
        "WAL checkpoint baseline final was busy (busy=1, log_frames=0, checkpointed_frames=0)"
    );

    let incomplete_error = validate_checkpoint_truncate_status("baseline final", (0, 1, 0))
        .expect_err("remaining WAL frames must not be accepted");
    assert_eq!(
        incomplete_error,
        "WAL checkpoint baseline final was incomplete (busy=0, log_frames=1, checkpointed_frames=0)"
    );

    let pending_error = validate_checkpoint_truncate_status("baseline final", (0, 0, 1))
        .expect_err("pending checkpointed frames must not be accepted");
    assert_eq!(
        pending_error,
        "WAL checkpoint baseline final was incomplete (busy=0, log_frames=0, checkpointed_frames=1)"
    );
}
