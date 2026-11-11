//! The seccomp filter of a child: what Landlock cannot say. Which socket
//! families it may open (UDP, Unix sockets and raw protocols have no Landlock
//! rule), the kernel keyring (a secret store outside the file system), io_uring
//! (whose operations open sockets without `socket(2)`), and keystrokes pushed
//! into a terminal. Everything else is allowed: files and TCP are Landlock's,
//! processes are the namespaces'.

use crate::Services;
use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule, TargetArch,
};
use std::collections::BTreeMap;

/// Families an engine or a networked server opens: IP, and the routing
/// netlink that the resolver and `getifaddrs` read.
const NETWORK_FAMILIES: [i32; 3] = [libc::AF_INET, libc::AF_INET6, libc::AF_NETLINK];

/// Refused whatever the profile, with `EPERM`.
const REFUSED: [libc::c_long; 6] = [
    libc::SYS_keyctl,
    libc::SYS_add_key,
    libc::SYS_request_key,
    libc::SYS_io_uring_setup,
    libc::SYS_io_uring_enter,
    libc::SYS_io_uring_register,
];

/// The families of `socket(2)` a profile may open: none for the kernel, IP
/// and netlink for the others. Never a Unix socket, as under Seatbelt: neither
/// the SSH agent, D-Bus and the secret stores behind it, nor a socket left in
/// the worktree. `socketpair(2)`, which reaches nobody, stays allowed.
pub(crate) fn families(services: Services) -> &'static [i32] {
    match services {
        // EngineLoopback is refused before any launch: closed if it ever gets here.
        Services::None | Services::EngineLoopback => &[],
        Services::Engine | Services::Network => &NETWORK_FAMILIES,
    }
}

/// The compiled filter for this machine's architecture.
pub(crate) fn program(services: Services) -> Result<BpfProgram, String> {
    let error = |e: seccompiler::BackendError| format!("seccomp : {e}");
    let arch =
        TargetArch::try_from(std::env::consts::ARCH).map_err(|e| format!("seccomp : {e}"))?;
    let mut rules: BTreeMap<i64, Vec<SeccompRule>> = BTreeMap::new();
    for syscall in REFUSED {
        rules.insert(syscall, Vec::new());
    }
    // `socket(family, …)` refused unless the family is one of these: every
    // condition of a rule must hold, so one rule of "differs from each".
    let allowed = families(services);
    let socket = if allowed.is_empty() {
        Vec::new()
    } else {
        let conditions = allowed
            .iter()
            .map(|family| {
                SeccompCondition::new(0, SeccompCmpArgLen::Dword, SeccompCmpOp::Ne, *family as u64)
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(error)?;
        vec![SeccompRule::new(conditions).map_err(error)?]
    };
    rules.insert(libc::SYS_socket, socket);
    // A terminal inherited from the user's shell: no keystrokes pushed into it.
    // An ioctl request is a c_ulong with glibc, a c_int with musl (escape-server).
    #[allow(clippy::unnecessary_cast)]
    let requests = [libc::TIOCSTI as u64, libc::TIOCLINUX as u64];
    let ioctl = requests
        .into_iter()
        .map(|request| {
            SeccompCondition::new(1, SeccompCmpArgLen::Dword, SeccompCmpOp::Eq, request)
                .and_then(|condition| SeccompRule::new(vec![condition]))
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(error)?;
    rules.insert(libc::SYS_ioctl, ioctl);
    let filter = SeccompFilter::new(
        rules,
        SeccompAction::Allow,
        SeccompAction::Errno(libc::EPERM as u32),
        arch,
    )
    .map_err(error)?;
    filter.try_into().map_err(error)
}

/// Installs the filter on the calling thread, for good (`no_new_privs` is set
/// by Landlock before).
pub(crate) fn apply(program: &BpfProgram) -> Result<(), String> {
    seccompiler::apply_filter(program).map_err(|e| format!("seccomp : {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kernel_opens_no_socket_and_nothing_opens_a_unix_one() {
        assert!(families(Services::None).is_empty());
        for services in [Services::Engine, Services::Network] {
            let allowed = families(services);
            assert!(allowed.contains(&libc::AF_INET) && allowed.contains(&libc::AF_INET6));
            assert!(!allowed.contains(&libc::AF_UNIX) && !allowed.contains(&libc::AF_PACKET));
        }
        for services in [Services::None, Services::Engine, Services::Network] {
            assert!(!program(services).unwrap().is_empty());
        }
    }
}
