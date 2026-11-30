//! Output-token bound sizing tests: the default cap, the model's output
//! limit, the context the prompt leaves, and a thinking budget.

use super::request_output_bound;

/// Returns the bound as a plain count.
fn bound(
    model_max: Option<u64>,
    context_window: Option<u64>,
    input_tokens: u64,
    thinking_budget: Option<u64>,
) -> u32 {
    request_output_bound(model_max, context_window, input_tokens, thinking_budget).get()
}

#[test]
fn unknown_limits_send_the_default_cap() {
    // Arrange / Act / Assert
    assert_eq!(bound(None, None, 0, None), 32_000);
}

#[test]
fn a_large_output_limit_grows_the_cap_to_its_share() {
    // Arrange / Act / Assert
    assert_eq!(bound(Some(128_000), Some(1_000_000), 10_000, None), 38_400);
    assert_eq!(bound(Some(64_000), Some(400_000), 10_000, None), 32_000);
}

#[test]
fn a_small_output_limit_bounds_the_request() {
    // Arrange / Act / Assert
    assert_eq!(bound(Some(8_192), Some(128_000), 1_000, None), 8_192);
}

#[test]
fn the_context_left_after_the_prompt_bounds_the_request() {
    // Arrange / Act / Assert
    assert_eq!(bound(Some(128_000), Some(200_000), 180_000, None), 18_976);
}

#[test]
fn a_full_context_still_leaves_room_for_an_answer() {
    // Arrange / Act / Assert
    assert_eq!(bound(None, Some(32_768), 40_000, None), 1_024);
}

#[test]
fn a_thinking_budget_raises_the_cap_to_leave_room_for_the_answer() {
    // Arrange / Act / Assert
    assert_eq!(bound(Some(128_000), None, 0, Some(64_000)), 65_024);
    assert_eq!(bound(Some(48_000), None, 0, Some(64_000)), 48_000);
    assert_eq!(bound(None, None, 0, Some(8_000)), 32_000);
}

#[test]
fn bounds_fit_the_wire_type() {
    // Arrange / Act / Assert
    assert_eq!(bound(Some(u64::MAX), None, 0, None), u32::MAX);
    assert_eq!(bound(Some(0), None, 0, None), 1);
}
