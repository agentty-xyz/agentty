use ag_sync_types::model::MemberRole;

use crate::domain::refusal::SyncError;
use crate::store::postgres::invitation::role_of;

#[test]
fn a_stored_role_is_owner_or_member_and_nothing_else() {
    // Arrange
    let stored = ["owner", "member", "admin"];

    // Act
    let roles = stored.map(role_of);

    // Assert
    assert!(matches!(roles[0], Ok(MemberRole::Owner)));
    assert!(matches!(roles[1], Ok(MemberRole::Member)));
    assert!(matches!(roles[2], Err(SyncError::Internal(_))));
}
