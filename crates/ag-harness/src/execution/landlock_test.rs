//! Landlock write enforcement unit tests for ABI requirements, handled
//! rights, grant identity, and kernel rejection handling.

use super::{
    ACCESS_REFER, ACCESS_RESOLVE_UNIX, ACCESS_TRUNCATE, DEVICE_ACCESS, GRANT_ACCESS,
    SCOPE_ABSTRACT_UNIX_SOCKET, confines_unix_sockets, enforceable, ruleset_access,
    validate_write_grants, verify_grant_identity,
};
use crate::execution::contract::ExecutionError;

#[test]
fn write_grants_require_the_truncate_capable_abi() {
    // Arrange / Act / Assert
    assert_eq!(validate_write_grants(0, -1), Ok(()));
    assert_eq!(validate_write_grants(0, 3), Ok(()));
    assert_eq!(
        validate_write_grants(1, 2),
        Err(ExecutionError::Unsupported)
    );
    assert_eq!(
        validate_write_grants(1, -1),
        Err(ExecutionError::Unsupported)
    );
    assert_eq!(validate_write_grants(1, 3), Ok(()));
    assert!(!enforceable(2));
    assert!(enforceable(4));
}

#[test]
fn handled_rights_cover_link_rename_and_truncate_bypasses() {
    // Arrange / Act
    let (access, scoped) = ruleset_access(3, true, false).expect("supported ABI");
    let unavailable = ruleset_access(2, true, false);

    // Assert
    assert_eq!(access, GRANT_ACCESS);
    assert_eq!(scoped, 0);
    assert_eq!(access & ACCESS_REFER, ACCESS_REFER);
    assert_eq!(access & ACCESS_TRUNCATE, ACCESS_TRUNCATE);
    assert_eq!(DEVICE_ACCESS & GRANT_ACCESS, DEVICE_ACCESS);
    assert!(unavailable.is_err());
}

#[test]
fn unix_socket_grants_require_path_and_abstract_socket_confinement() {
    // Arrange / Act / Assert
    assert!(!confines_unix_sockets(-1));
    assert!(!confines_unix_sockets(8));
    assert!(confines_unix_sockets(9));
    assert!(ruleset_access(8, false, true).is_err());
    assert!(ruleset_access(8, true, true).is_err());
    assert_eq!(
        ruleset_access(9, false, true).expect("socket grants"),
        (ACCESS_RESOLVE_UNIX, SCOPE_ABSTRACT_UNIX_SOCKET)
    );
    assert_eq!(
        ruleset_access(9, true, true).expect("write and socket grants"),
        (
            GRANT_ACCESS | ACCESS_RESOLVE_UNIX,
            SCOPE_ABSTRACT_UNIX_SOCKET
        )
    );
    assert_eq!(GRANT_ACCESS & ACCESS_RESOLVE_UNIX, 0);
}

#[test]
fn grant_identity_requires_the_validated_device_and_inode() {
    // Arrange / Act / Assert
    assert!(verify_grant_identity(Some((7, 9)), (7, 9)).is_ok());
    assert!(verify_grant_identity(Some((7, 9)), (7, 8)).is_err());
    assert!(verify_grant_identity(None, (7, 9)).is_err());
}

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::BTreeMap;

    use rustix::fs::{Mode, OFlags};

    use super::super::{GRANT_ACCESS, abi, add_rule, confine, enforceable, restrict, ruleset};
    use crate::execution::contract::ReadScope;
    use crate::execution::wire::Launch;

    fn launch(workspace: &std::path::Path) -> Launch {
        Launch {
            arguments: vec![],
            directory: workspace.to_path_buf(),
            environment: BTreeMap::new(),
            executable: "/bin/bash".into(),
            external_reads: vec![],
            git_metadata: vec![workspace.join(".git")],
            hidden_paths: vec![],
            host_information: true,
            launcher: "/trusted/launcher".into(),
            linux_bubblewrap: None,
            network: false,
            read_scope: ReadScope::Granted,
            system: false,
            unix_sockets: vec![],
            workspace: workspace.to_path_buf(),
            write_file_nodes: vec![],
            write_files: vec![],
            write_nodes: vec![],
            writes: vec![],
        }
    }

    #[test]
    fn kernel_rejections_surface_as_errors_without_restricting_the_caller() {
        // Arrange
        let device = rustix::fs::open("/dev/null", OFlags::PATH | OFlags::CLOEXEC, Mode::empty())
            .expect("device descriptor");

        // Act / Assert
        assert!(
            ruleset(0, 0).is_err(),
            "an empty handled-access set is rejected"
        );
        if !enforceable(abi()) {
            assert!(ruleset(GRANT_ACCESS, 0).is_err(), "unavailable Landlock");

            return;
        }
        let handled = ruleset(GRANT_ACCESS, 0).expect("ruleset");
        assert!(
            add_rule(&handled, &device, GRANT_ACCESS).is_err(),
            "directory rights cannot attach to a device file"
        );
        assert!(
            restrict(&device).is_err(),
            "a non-ruleset descriptor cannot restrict the thread"
        );
    }

    #[test]
    fn confinement_without_grants_probes_nothing_and_failures_precede_restriction() {
        // Arrange
        let directory = tempfile::tempdir().expect("workspace");
        let workspace = directory.path().canonicalize().expect("canonical");
        std::fs::create_dir(workspace.join("output")).expect("grant");
        let mut configuration = launch(&workspace);

        // Act / Assert
        assert_ne!(abi(), 0);
        confine(&configuration).expect("no grants apply no ruleset");
        configuration.writes.push(workspace.join("missing"));
        configuration.write_nodes.push((1, 1));
        assert!(confine(&configuration).is_err(), "missing grant directory");
        configuration.writes = vec![workspace.join("output")];
        configuration.write_nodes = vec![(u64::MAX, u64::MAX)];
        assert!(confine(&configuration).is_err(), "swapped grant identity");
        configuration.write_nodes = vec![];
        assert!(confine(&configuration).is_err(), "absent grant identity");
        configuration.writes = vec![];
        configuration.write_files = vec![workspace.join("missing.lock")];
        configuration.write_file_nodes = vec![(1, 1)];
        assert!(confine(&configuration).is_err(), "missing cache file");
        std::fs::write(workspace.join("cache.lock"), "").expect("cache file");
        configuration.write_files = vec![workspace.join("cache.lock")];
        assert!(confine(&configuration).is_err(), "swapped cache file");
    }

    #[test]
    fn socket_grants_open_their_anchors_before_any_restriction() {
        // Arrange
        let directory = tempfile::tempdir().expect("workspace");
        let workspace = directory.path().canonicalize().expect("canonical");
        // `mknod` makes a socket file without opening a socket, which
        // Agentty's own sandbox refuses.
        let socket = workspace.join("agent");
        rustix::fs::mknodat(
            rustix::fs::CWD,
            &socket,
            rustix::fs::FileType::Socket,
            Mode::from_raw_mode(0o600),
            0,
        )
        .expect("socket file");
        std::fs::write(workspace.join("file"), "").expect("regular file");
        let mut configuration = launch(&workspace);

        // Act / Assert
        // A socket's anchor opens, and an invalid write grant then fails
        // the launch before any ruleset exists.
        configuration.unix_sockets = vec![workspace.join("missing"), socket.clone()];
        configuration.writes = vec![workspace.join("missing-directory")];
        configuration.write_nodes = vec![(1, 1)];
        assert!(confine(&configuration).is_err(), "missing grant directory");
        configuration.writes = vec![];
        configuration.write_nodes = vec![];
        configuration.unix_sockets = vec![workspace.join("agent/child")];
        assert!(
            confine(&configuration).is_err(),
            "socket path through a file"
        );
        // A directory would extend the right to every socket beneath it.
        for path in [workspace.clone(), workspace.join("file")] {
            configuration.unix_sockets = vec![path];
            assert!(confine(&configuration).is_err(), "not a socket");
        }
        configuration.unix_sockets = vec![socket.clone()];
        configuration.network = true;
        assert!(
            confine(&configuration).is_err(),
            "socket grants exclude the network grant"
        );
        configuration.network = false;
        if super::super::confines_unix_sockets(abi()) {
            let handled = ruleset(
                super::super::ACCESS_RESOLVE_UNIX,
                super::super::SCOPE_ABSTRACT_UNIX_SOCKET,
            )
            .expect("socket ruleset");
            let anchor = rustix::fs::open(
                &socket,
                OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .expect("socket anchor");
            add_rule(&handled, &anchor, super::super::ACCESS_RESOLVE_UNIX)
                .expect("a socket file takes the path right");
        } else {
            configuration.unix_sockets = vec![socket];
            assert!(
                confine(&configuration).is_err(),
                "kernels without path confinement refuse socket grants"
            );
        }
    }
}
