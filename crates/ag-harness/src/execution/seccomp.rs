//! Deny native and alternate-ABI access to networking and host kernel services.

use std::io;

/// Address families a command may open sockets in under the network grant:
/// IPv4 and IPv6.
const NETWORK_FAMILIES: [u32; 2] = [2, 10];
/// Address family of Unix-domain sockets: the anonymous socket pairs
/// `socketpair` may create, and, with Unix-socket grants, the sockets that
/// connect to them.
const UNIX_FAMILY: u32 = 1;
/// Unix-domain socket types a command may create: stream and
/// sequenced-packet sockets. Their pairs stay connected to each other and
/// refuse other peers, so they reach nothing outside the two ends a command
/// holds; a datagram socket could address any socket on each send.
const CONNECTED_TYPES: [u32; 2] = [1, 5];
/// Bits of a socket type argument that name the type, without
/// `SOCK_NONBLOCK` and `SOCK_CLOEXEC`.
const SOCKET_TYPE_MASK: u32 = 0xf;

/// Returns the filter the Linux sandbox installs: it kills alternate ABIs,
/// refuses networking, keyrings, namespaces, mounts, tracing, and similar
/// host kernel services, and, without the host-information grant, `uname`.
/// The network grant opens IPv4 and IPv6 sockets, and Unix-socket grants
/// (`unix_sockets`) open Unix-domain stream and sequenced-packet sockets
/// when the network grant is absent; every other socket family and type
/// stays refused. Unix-domain sockets
/// stay closed without such grants, because Landlock confines which socket
/// paths and abstract names they reach only once the launcher handles them.
/// It allows connected Unix-domain stream and sequenced-packet socket
/// pairs, and no other socket pair.
pub(super) fn filter(
    host_information: bool,
    network: bool,
    unix_sockets: bool,
    architecture: &str,
) -> io::Result<Vec<u8>> {
    let (architecture, denied, socket, socketpair, uname, clone) = match architecture {
        "x86_64" => (
            0xc000_003e_u32,
            &[
                101, 155, 165, 166, 169, 175, 176, 246, 248, 249, 250, 272, 298, 303, 304, 308,
                310, 311, 321, 323, 425, 426, 427, 428, 429, 430, 431, 432, 433, 442,
            ][..],
            41,
            53,
            63,
            56,
        ),
        "aarch64" => (
            0xc000_00b7_u32,
            &[
                40, 41, 97, 104, 105, 106, 117, 142, 217, 218, 219, 241, 264, 265, 268, 270, 271,
                280, 282, 425, 426, 427, 428, 429, 430, 431, 432, 433, 442,
            ][..],
            198,
            199,
            160,
            220,
        ),
        _ => return Err(io::Error::other("unsupported seccomp architecture")),
    };
    // Unix-domain sockets never open beside the network grant: in the shared
    // network namespace commands could listen on abstract names that host
    // programs connect to.
    let unix_sockets = unix_sockets && !network;
    let mut program = Vec::new();
    // BPF LD ABS arch; JEQ native; RET KILL_PROCESS; LD ABS syscall.
    instruction(&mut program, 0x20, 0, 0, 4);
    instruction(&mut program, 0x15, 1, 0, architecture);
    instruction(&mut program, 0x06, 0, 0, 0x8000_0000);
    instruction(&mut program, 0x20, 0, 0, 0);
    // Reject the x32 syscall bit even when AUDIT_ARCH_X86_64 matches.
    instruction(&mut program, 0x45, 0, 1, 0x4000_0000);
    instruction(&mut program, 0x06, 0, 0, 0x8000_0000);
    for number in denied
        .iter()
        .copied()
        .chain((!network && !unix_sockets).then_some(socket))
        .chain((!host_information).then_some(uname))
    {
        instruction(&mut program, 0x15, 0, 1, number);
        instruction(&mut program, 0x06, 0, 0, 0x0005_0001);
    }
    if network || unix_sockets {
        // socket: allow the granted families and types and refuse every
        // other one. Allowing returns at once, so later checks still see
        // the syscall number in the accumulator.
        let mut checks = 0;
        if network {
            checks += 2;
        }
        if unix_sockets {
            checks += 5;
        }
        instruction(&mut program, 0x15, 0, checks + 3, socket);
        instruction(&mut program, 0x20, 0, 0, 16);
        if network {
            // Each jumps past the checks after it and the refusal.
            instruction(&mut program, 0x15, checks, 0, NETWORK_FAMILIES[0]);
            instruction(&mut program, 0x15, checks - 1, 0, NETWORK_FAMILIES[1]);
        }
        if unix_sockets {
            instruction(&mut program, 0x15, 0, 4, UNIX_FAMILY);
            connected_type(&mut program);
        }
        instruction(&mut program, 0x06, 0, 0, 0x0005_0001);
        instruction(&mut program, 0x06, 0, 0, 0x7fff_0000);
    }
    // socketpair: allow connected Unix-domain stream and sequenced-packet
    // pairs, which async runtimes create for signal handling, and refuse
    // every other family and type: a datagram end could still send to any
    // socket path or abstract name.
    instruction(&mut program, 0x15, 0, 8, socketpair);
    instruction(&mut program, 0x20, 0, 0, 16);
    instruction(&mut program, 0x15, 0, 4, UNIX_FAMILY);
    connected_type(&mut program);
    instruction(&mut program, 0x06, 0, 0, 0x0005_0001);
    instruction(&mut program, 0x06, 0, 0, 0x7fff_0000);
    // clone3 lacks inspectable flags; ENOSYS lets runtimes use ordinary clone.
    instruction(&mut program, 0x15, 0, 1, 435);
    instruction(&mut program, 0x06, 0, 0, 0x0005_0026);
    // Ordinary forks/threads remain available. A nested user namespace must
    // not regain capabilities or change the mount isolation.
    instruction(&mut program, 0x15, 0, 3, clone);
    instruction(&mut program, 0x20, 0, 0, 16);
    instruction(&mut program, 0x45, 0, 1, 0x7e02_0000);
    instruction(&mut program, 0x06, 0, 0, 0x0005_0001);
    instruction(&mut program, 0x06, 0, 0, 0x7fff_0000);

    Ok(program)
}

#[cfg(test)]
#[path = "seccomp_test.rs"]
mod tests;

/// Appends the type check of a Unix-domain socket or socket pair: the two
/// instructions after it refuse and allow it, in that order.
fn connected_type(program: &mut Vec<u8>) {
    instruction(program, 0x20, 0, 0, 24);
    // Drop `SOCK_NONBLOCK` and `SOCK_CLOEXEC` from the type.
    instruction(program, 0x54, 0, 0, SOCKET_TYPE_MASK);
    instruction(program, 0x15, 2, 0, CONNECTED_TYPES[0]);
    instruction(program, 0x15, 1, 0, CONNECTED_TYPES[1]);
}

fn instruction(program: &mut Vec<u8>, code: u16, yes: u8, no: u8, value: u32) {
    program.extend_from_slice(&code.to_ne_bytes());
    program.extend_from_slice(&[yes, no]);
    program.extend_from_slice(&value.to_ne_bytes());
}
