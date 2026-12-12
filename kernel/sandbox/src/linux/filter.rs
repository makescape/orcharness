//! The seccomp filter of a child: what Landlock cannot say. Which socket
//! families it may open (UDP, Unix sockets and raw protocols have no Landlock
//! rule), the kernel keyring (a secret store outside the file system), io_uring
//! (whose operations open sockets without `socket(2)`), and keystrokes pushed
//! into a terminal. Everything else is allowed: files and TCP are Landlock's,
//! processes are the namespaces'. Without namespaces (`landlock_only`, the
//! fallback where user namespaces are refused), `program_without_namespaces`
//! refuses more.

use crate::Services;
use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule, TargetArch,
};
use std::collections::BTreeMap;

/// Families an engine or a networked server opens: IP, and the routing
/// netlink that the resolver and `getifaddrs` read.
const NETWORK_FAMILIES: [i32; 3] = [libc::AF_INET, libc::AF_INET6, libc::AF_NETLINK];

/// Types of `socketpair(2)` refused whatever the profile: a datagram Unix socket
/// (`SOCK_RAW` is its alias) may `sendto` any socket named by a path, the journal's
/// included, which neither Landlock below ABI 9 nor the network namespace holds. A
/// stream or seqpacket pair is connected for good and reaches only its twin.
const PAIR_TYPES_REFUSED: [i32; 2] = [libc::SOCK_DGRAM, libc::SOCK_RAW];
/// The type bits of `socketpair`'s second argument, without `SOCK_CLOEXEC` and
/// `SOCK_NONBLOCK`.
const SOCK_TYPE_MASK: u64 = 0xf;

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
/// the worktree. `socketpair(2)` stays allowed for the connected types alone
/// ([`PAIR_TYPES_REFUSED`]).
pub(crate) fn families(services: Services) -> &'static [i32] {
    match services {
        Services::None => &[],
        Services::Engine | Services::EngineLoopback | Services::Network => &NETWORK_FAMILIES,
    }
}

/// The compiled filter for this machine's architecture.
pub(crate) fn program(services: Services) -> Result<BpfProgram, String> {
    program_with(services, BTreeMap::new())
}

/// [`program`] with `extra` refused on top (the mode without namespaces).
fn program_with(
    services: Services,
    extra: BTreeMap<i64, Vec<SeccompRule>>,
) -> Result<BpfProgram, String> {
    let error = |e: seccompiler::BackendError| format!("seccomp: {e}");
    let arch = TargetArch::try_from(std::env::consts::ARCH).map_err(|e| format!("seccomp: {e}"))?;
    let mut rules: BTreeMap<i64, Vec<SeccompRule>> = extra;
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
    let pairs = PAIR_TYPES_REFUSED
        .into_iter()
        .map(|kind| {
            SeccompCondition::new(
                1,
                SeccompCmpArgLen::Dword,
                SeccompCmpOp::MaskedEq(SOCK_TYPE_MASK),
                kind as u64,
            )
            .and_then(|condition| SeccompRule::new(vec![condition]))
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(error)?;
    rules.insert(libc::SYS_socketpair, pairs);
    // A terminal inherited from the user's shell: no keystrokes pushed into it.
    // An ioctl request is a c_ulong with glibc, a c_int with musl (orcharness-kernel-server).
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
    let program = filter.try_into().map_err(error)?;
    #[cfg(target_arch = "x86_64")]
    let program = native_abi::guard(program);
    Ok(program)
}

#[cfg(target_arch = "x86_64")]
mod native_abi {
    use seccompiler::{sock_filter, BpfProgram};

    const ARCH: u32 = 0xc000_003e; // AUDIT_ARCH_X86_64
    const X32: u32 = 0x4000_0000;
    const LOAD: u16 = (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16;
    const EQUAL: u16 = (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16;
    const AT_LEAST: u16 = (libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K) as u16;
    const RETURN: u16 = (libc::BPF_RET | libc::BPF_K) as u16;
    const REFUSE: u32 = libc::SECCOMP_RET_ERRNO | libc::EPERM as u32;

    pub(super) fn guard(mut filter: BpfProgram) -> BpfProgram {
        // seccomp_data starts with the syscall number and audit architecture.
        // Leave the compiler's architecture policy in charge of all other ABIs.
        let op = |code, jt, jf, k| sock_filter { code, jt, jf, k };
        filter.splice(
            ..0,
            [
                op(LOAD, 0, 0, 4),
                op(EQUAL, 0, 3, ARCH),
                op(LOAD, 0, 0, 0),
                op(AT_LEAST, 0, 1, X32),
                op(RETURN, 0, 0, REFUSE),
            ],
        );
        filter
    }

    #[cfg(test)]
    #[test]
    fn the_native_filter_refuses_x32_before_matching_individual_syscalls() {
        let filter = super::program(crate::Services::None).unwrap();
        let decision = |nr, arch| {
            let data = [nr, arch]; // The two words of synthetic seccomp_data used here.
            let mut accumulator = 0;
            let mut next = 0;
            while next < 5 {
                let op = &filter[next];
                next += 1;
                match op.code {
                    LOAD => accumulator = data[op.k as usize / 4],
                    EQUAL => next += usize::from(if accumulator == op.k { op.jt } else { op.jf }),
                    AT_LEAST => {
                        next += usize::from(if accumulator >= op.k { op.jt } else { op.jf })
                    }
                    RETURN => return Some(op.k),
                    _ => panic!("unexpected instruction in ABI guard"),
                }
            }
            None
        };
        assert_eq!(decision(X32, ARCH), Some(REFUSE));
        assert_eq!(decision(X32 + 1, ARCH), Some(REFUSE));
        assert_eq!(decision(X32 - 1, ARCH), None);
        assert_eq!(decision(X32, 0), None);
    }
}

/// Syscalls numbered alike on every architecture seccompiler knows (x86_64,
/// aarch64, riscv64: the shared table from Linux 5.1 on), not in every libc target.
const SYS_FCHMODAT2: i64 = 452;
const SYS_SETXATTRAT: i64 = 463;
const SYS_REMOVEXATTRAT: i64 = 466;

/// Refused without namespaces, whatever their arguments: what Landlock does not
/// cover on a file it lets the program read, or on a denied root it cannot hide
/// (mode, owner, extended attributes, times: a `chmod` of a key in the home), what
/// the PID namespace held (tracing and reading another process's memory), and any
/// new namespace.
const REFUSED_WITHOUT_NAMESPACES: &[i64] = &[
    libc::SYS_fchmod,
    libc::SYS_fchmodat,
    SYS_FCHMODAT2,
    libc::SYS_fchown,
    libc::SYS_fchownat,
    libc::SYS_setxattr,
    libc::SYS_lsetxattr,
    libc::SYS_fsetxattr,
    SYS_SETXATTRAT,
    libc::SYS_removexattr,
    libc::SYS_lremovexattr,
    libc::SYS_fremovexattr,
    SYS_REMOVEXATTRAT,
    libc::SYS_utimensat,
    libc::SYS_ptrace,
    libc::SYS_process_vm_readv,
    libc::SYS_process_vm_writev,
    libc::SYS_pidfd_getfd,
    libc::SYS_unshare,
    libc::SYS_setns,
];

/// Refused to the kernel without namespaces: it stays in the keeper's process
/// group, a second hold besides the keeper's subreaper. An engine or a networked
/// server keeps them: Node's `detached` children call `setsid`, and the keeper still
/// kills such a descendant (`landlock_only::run`).
const PROCESS_GROUP: [i64; 2] = [libc::SYS_setsid, libc::SYS_setpgid];

/// The legacy forms x86_64 still has (aarch64 and riscv64 only have the `*at` ones).
#[cfg(target_arch = "x86_64")]
const LEGACY_REFUSED_WITHOUT_NAMESPACES: &[i64] = &[
    libc::SYS_chmod,
    libc::SYS_chown,
    libc::SYS_lchown,
    libc::SYS_utime,
    libc::SYS_utimes,
    libc::SYS_futimesat,
];
#[cfg(not(target_arch = "x86_64"))]
const LEGACY_REFUSED_WITHOUT_NAMESPACES: &[i64] = &[];

/// Refused without namespaces unless they target the caller itself (pid 0),
/// with the index of that argument: limits, priority and scheduling of the
/// task's other processes of the same uid, which Landlock does not scope.
const SELF_ONLY_WITHOUT_NAMESPACES: [(i64, u8); 7] = [
    (libc::SYS_prlimit64, 0),
    (libc::SYS_setpriority, 1),
    (libc::SYS_ioprio_set, 1),
    (libc::SYS_sched_setaffinity, 0),
    (libc::SYS_sched_setscheduler, 0),
    (libc::SYS_sched_setparam, 0),
    (libc::SYS_sched_setattr, 0),
];

/// Reads of extended attributes, refused without namespaces with `EOPNOTSUPP`, the
/// answer of a file system without them, which every tool takes as "none": Landlock
/// does not check them, and a denied root it cannot hide keeps attributes worth
/// reading (Chromium writes a download's URL, tokens included, in
/// `user.xdg.origin.url`). `getxattrat` and `listxattrat` share the table of Linux 6.13.
const XATTR_READS: [i64; 8] = [
    libc::SYS_getxattr,
    libc::SYS_lgetxattr,
    libc::SYS_fgetxattr,
    libc::SYS_listxattr,
    libc::SYS_llistxattr,
    libc::SYS_flistxattr,
    464,
    465,
];

/// `clone(2)` flags that make a namespace. `CLONE_NEWTIME` is not one of `clone`'s:
/// its bit is the exit signal's there.
const NAMESPACE_FLAGS: [u64; 7] = [
    libc::CLONE_NEWNS as u64,
    libc::CLONE_NEWCGROUP as u64,
    libc::CLONE_NEWUTS as u64,
    libc::CLONE_NEWIPC as u64,
    libc::CLONE_NEWUSER as u64,
    libc::CLONE_NEWPID as u64,
    libc::CLONE_NEWNET as u64,
];

/// The filters of the mode without namespaces (`landlock_only`), all installed:
/// [`program`]'s plus what the namespaces and the read-only mounts held, refused
/// with `EPERM` (`clone` with a namespace flag included); `clone3`, whose flags sit
/// in memory seccomp cannot read, with `ENOSYS`, so that the C library falls back
/// to `clone`; the reads of extended attributes ([`XATTR_READS`]) with `EOPNOTSUPP`.
pub(crate) fn programs_without_namespaces(services: Services) -> Result<Vec<BpfProgram>, String> {
    Ok(vec![
        program_without_namespaces(services)?,
        refusing(libc::ENOSYS, &[libc::SYS_clone3])?,
        refusing(libc::EOPNOTSUPP, &XATTR_READS)?,
    ])
}

/// A filter that refuses `syscalls` with `errno`, whatever their arguments.
fn refusing(errno: i32, syscalls: &[i64]) -> Result<BpfProgram, String> {
    let error = |e: seccompiler::BackendError| format!("seccomp: {e}");
    let arch = TargetArch::try_from(std::env::consts::ARCH).map_err(|e| format!("seccomp: {e}"))?;
    let rules = syscalls.iter().map(|s| (*s, Vec::new())).collect();
    let filter = SeccompFilter::new(
        rules,
        SeccompAction::Allow,
        SeccompAction::Errno(errno as u32),
        arch,
    )
    .map_err(error)?;
    filter.try_into().map_err(error)
}

/// The first of [`programs_without_namespaces`]: refusals with `EPERM`.
fn program_without_namespaces(services: Services) -> Result<BpfProgram, String> {
    let error = |e: seccompiler::BackendError| format!("seccomp: {e}");
    let kernel: &[i64] = if services == Services::None {
        &PROCESS_GROUP
    } else {
        &[]
    };
    let mut extra: BTreeMap<i64, Vec<SeccompRule>> = REFUSED_WITHOUT_NAMESPACES
        .iter()
        .chain(LEGACY_REFUSED_WITHOUT_NAMESPACES)
        .chain(kernel)
        .map(|syscall| (*syscall, Vec::new()))
        .collect();
    for (syscall, argument) in SELF_ONLY_WITHOUT_NAMESPACES {
        let other = SeccompCondition::new(argument, SeccompCmpArgLen::Dword, SeccompCmpOp::Ne, 0)
            .and_then(|condition| SeccompRule::new(vec![condition]))
            .map_err(error)?;
        extra.insert(syscall, vec![other]);
    }
    let clone = NAMESPACE_FLAGS
        .into_iter()
        .map(|flag| {
            SeccompCondition::new(
                0,
                SeccompCmpArgLen::Dword,
                SeccompCmpOp::MaskedEq(flag),
                flag,
            )
            .and_then(|condition| SeccompRule::new(vec![condition]))
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(error)?;
    extra.insert(libc::SYS_clone, clone);
    program_with(services, extra)
}

/// Installs a filter on the calling thread, for good (`no_new_privs` is set
/// by Landlock before).
pub(crate) fn apply(program: &BpfProgram) -> Result<(), String> {
    seccompiler::apply_filter(program).map_err(|e| format!("seccomp: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kernel_opens_no_socket_and_nothing_opens_a_unix_one() {
        assert!(families(Services::None).is_empty());
        for services in [
            Services::Engine,
            Services::EngineLoopback,
            Services::Network,
        ] {
            let allowed = families(services);
            assert!(allowed.contains(&libc::AF_INET) && allowed.contains(&libc::AF_INET6));
            assert!(!allowed.contains(&libc::AF_UNIX) && !allowed.contains(&libc::AF_PACKET));
        }
        for services in [
            Services::None,
            Services::Engine,
            Services::EngineLoopback,
            Services::Network,
        ] {
            assert!(!program(services).unwrap().is_empty());
        }
    }

    #[test]
    fn without_namespaces_the_filter_only_adds_refusals() {
        for services in [Services::None, Services::Engine, Services::Network] {
            let product = program(services).unwrap();
            let bare = program_without_namespaces(services).unwrap();
            assert!(bare.len() > product.len());
            assert_eq!(programs_without_namespaces(services).unwrap().len(), 3);
            // The product's own filter is the one it always was.
            assert_eq!(program_with(services, BTreeMap::new()).unwrap(), product);
        }
        let refused = |syscall| REFUSED_WITHOUT_NAMESPACES.contains(&syscall);
        for syscall in [
            libc::SYS_fchmodat,
            SYS_FCHMODAT2,
            libc::SYS_fchownat,
            libc::SYS_setxattr,
            libc::SYS_utimensat,
            libc::SYS_ptrace,
            libc::SYS_process_vm_writev,
        ] {
            assert!(refused(syscall), "{syscall}");
        }
        // Refused to the kernel alone (`PROCESS_GROUP`), never to every profile.
        assert!(PROCESS_GROUP.iter().all(|syscall| !refused(*syscall)));
        // Not refused: what the read-only kernel does on its own scratch files.
        for syscall in [libc::SYS_openat, libc::SYS_renameat2, libc::SYS_unlinkat] {
            assert!(!refused(syscall), "{syscall}");
        }
    }
}
