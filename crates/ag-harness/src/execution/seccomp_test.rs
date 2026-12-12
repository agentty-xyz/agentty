//! Seccomp filter unit tests for denied syscalls, alternate ABIs, and
//! unsupported architectures.

use super::filter;

fn evaluate(program: &[u8], syscall: u32, arch: u32, flags: u32) -> u32 {
    evaluate_arguments(program, syscall, arch, [flags, 0])
}

/// Runs `program` for `syscall` on `arch` with the low 32 bits of its first
/// two arguments.
fn evaluate_arguments(program: &[u8], syscall: u32, arch: u32, arguments: [u32; 2]) -> u32 {
    let mut accumulator = 0;
    let mut position = 0;
    loop {
        let instruction = &program[position * 8..][..8];
        let code = u16::from_ne_bytes(instruction[..2].try_into().expect("opcode"));
        let value = u32::from_ne_bytes(instruction[4..].try_into().expect("operand"));
        let jump = match code {
            0x20 => {
                accumulator = match value {
                    0 => syscall,
                    4 => arch,
                    16 => arguments[0],
                    24 => arguments[1],
                    _ => unreachable!("unexpected seccomp load"),
                };
                None
            }
            0x54 => {
                accumulator &= value;
                None
            }
            0x15 => Some(accumulator == value),
            0x45 => Some(accumulator & value != 0),
            0x06 => return value,
            _ => unreachable!("unexpected BPF instruction"),
        };
        position += 1 + jump.map_or(0, |yes| usize::from(instruction[if yes { 2 } else { 3 }]));
    }
}

#[test]
fn kernel_filter_rejects_alternate_abis_network_keyrings_and_nested_namespaces() {
    // Arrange
    for (architecture, arch, clone, socket, keyctl, uname) in [
        ("x86_64", 0xc000_003e, 56, 41, 250, 63),
        ("aarch64", 0xc000_00b7, 220, 198, 219, 160),
    ] {
        let program = filter(true, false, false, architecture).expect("filter");

        // Act / Assert
        assert_eq!(evaluate(&program, 0, 0, 0), 0x8000_0000);
        assert_eq!(evaluate(&program, 0x4000_0000, arch, 0), 0x8000_0000);
        for syscall in [socket, keyctl, 428, 429, 430, 431, 432, 433, 442] {
            assert_eq!(evaluate(&program, syscall, arch, 0), 0x0005_0001);
        }
        assert_eq!(evaluate(&program, 435, arch, 0), 0x0005_0026);
        for flags in [
            0x0002_0000,
            0x0200_0000,
            0x0400_0000,
            0x0800_0000,
            0x1000_0000,
            0x2000_0000,
            0x4000_0000,
        ] {
            assert_eq!(evaluate(&program, clone, arch, flags), 0x0005_0001);
        }
        assert_eq!(evaluate(&program, clone, arch, 17), 0x7fff_0000);
        assert_eq!(evaluate(&program, uname, arch, 0), 0x7fff_0000);
        let restricted = filter(false, false, false, architecture).expect("restricted filter");
        assert_eq!(evaluate(&restricted, uname, arch, 0), 0x0005_0001);
    }
}

#[test]
fn network_grant_opens_only_ip_sockets_and_keeps_every_other_denial() {
    // Arrange
    for (architecture, arch, clone, socket, socketpair, keyctl) in [
        ("x86_64", 0xc000_003e, 56, 41, 53, 250),
        ("aarch64", 0xc000_00b7, 220, 198, 199, 219),
    ] {
        let program = filter(true, true, false, architecture).expect("network filter");

        // Act / Assert
        for (family, expected) in [
            (2, 0x7fff_0000),
            (10, 0x7fff_0000),
            (1, 0x0005_0001),
            (16, 0x0005_0001),
        ] {
            assert_eq!(evaluate(&program, socket, arch, family), expected);
        }
        for syscall in [keyctl, 442] {
            assert_eq!(evaluate(&program, syscall, arch, 0), 0x0005_0001);
        }
        assert_eq!(evaluate(&program, socketpair, arch, 2), 0x0005_0001);
        assert_eq!(evaluate(&program, 435, arch, 0), 0x0005_0026);
        assert_eq!(evaluate(&program, clone, arch, 0x1000_0000), 0x0005_0001);
        assert_eq!(evaluate(&program, clone, arch, 17), 0x7fff_0000);
        assert_eq!(evaluate(&program, 0x4000_0000, arch, 0), 0x8000_0000);
    }
}

#[test]
fn only_connected_unix_socket_pairs_are_allowed_with_or_without_the_network_grant() {
    // Arrange
    for (architecture, arch, socket, socketpair) in [
        ("x86_64", 0xc000_003e, 41, 53),
        ("aarch64", 0xc000_00b7, 198, 199),
    ] {
        for network in [false, true] {
            let program = filter(true, network, false, architecture).expect("filter");
            let pair =
                |family, kind| evaluate_arguments(&program, socketpair, arch, [family, kind]);

            // Act / Assert
            // Stream, sequenced-packet, and stream with `SOCK_NONBLOCK` and
            // `SOCK_CLOEXEC`.
            for kind in [1, 5, 0x0008_0801] {
                assert_eq!(pair(1, kind), 0x7fff_0000);
            }
            // Datagram and raw pairs could address other sockets.
            for kind in [2, 3, 0x0008_0802] {
                assert_eq!(pair(1, kind), 0x0005_0001);
            }
            for family in [0, 2, 10, 16] {
                assert_eq!(pair(family, 1), 0x0005_0001);
            }
            assert_eq!(evaluate(&program, socket, arch, 1), 0x0005_0001);
        }
    }
}

#[test]
fn unix_socket_grants_open_only_unix_stream_and_sequenced_packet_sockets() {
    // Arrange
    for (architecture, arch, socket, socketpair, keyctl) in [
        ("x86_64", 0xc000_003e, 41, 53, 250),
        ("aarch64", 0xc000_00b7, 198, 199, 219),
    ] {
        for network in [false, true] {
            let program = filter(true, network, true, architecture).expect("filter");
            let open = |family, kind| evaluate_arguments(&program, socket, arch, [family, kind]);
            let ip = if network { 0x7fff_0000 } else { 0x0005_0001 };

            // Act / Assert
            // Stream, sequenced-packet, and stream with `SOCK_NONBLOCK` and
            // `SOCK_CLOEXEC`.
            for kind in [1, 5, 0x0008_0801] {
                assert_eq!(open(1, kind), 0x7fff_0000);
            }
            // Datagram and raw sockets could address any socket.
            for kind in [2, 3, 0x0008_0802] {
                assert_eq!(open(1, kind), 0x0005_0001);
            }
            for family in [2, 10] {
                assert_eq!(open(family, 1), ip);
            }
            for family in [0, 16] {
                assert_eq!(open(family, 1), 0x0005_0001);
            }
            assert_eq!(
                evaluate_arguments(&program, socketpair, arch, [1, 1]),
                0x7fff_0000
            );
            assert_eq!(
                evaluate_arguments(&program, socketpair, arch, [1, 2]),
                0x0005_0001
            );
            assert_eq!(evaluate(&program, keyctl, arch, 0), 0x0005_0001);
            assert_eq!(evaluate(&program, 435, arch, 0), 0x0005_0026);
        }
        // Without Unix-socket grants, Unix-domain sockets stay closed.
        for network in [false, true] {
            let program = filter(true, network, false, architecture).expect("filter");
            assert_eq!(
                evaluate_arguments(&program, socket, arch, [1, 1]),
                0x0005_0001
            );
        }
    }
}

#[test]
fn unsupported_architecture_cannot_produce_a_filter() {
    // Arrange / Act / Assert
    assert!(filter(true, false, false, "unknown").is_err());
}
