//! Versioned, one-exchange transport for standalone history. Operation DTOs
//! belong to the native service and do not share the legacy probe grammar.

use super::local::{DeadlineIo, IO_TIMEOUT, kernel_peer};
use super::{
    ContractError, PeerPolicy, Result, ServerPolicy, read_frame_bytes_bounded, read_sized_frame,
    require_frame_eof, valid_identity, valid_request_id, write_frame_bytes_bounded,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::time::Duration;

pub const VERSION: u16 = 1;
pub const SOCKET_NAME: &str = "agenturm-native-storage-v1.sock";
/// 16 KiB per observation for a 2,048-row native store batch, including
/// bounded identity and fact JSON escaping. A batch is always one frame.
pub const MAX_FRAME_BYTES: usize = 32 * 1024 * 1024;
const MAX_DELIVERY_FRAME: usize = 128 * 1024;
const MAX_ACK_FRAME: usize = 1024;
const DISPLAY_ACK_TIMEOUT: Duration = Duration::from_secs(32);

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request<T> {
    pub version: u16,
    pub request_id: String,
    pub receiver_id: String,
    pub operation: T,
}

impl<T> Request<T> {
    pub fn validate(&self) -> Result<()> {
        if self.version != VERSION
            || !valid_request_id(&self.request_id)
            || !valid_identity(&self.receiver_id)
        {
            return Err(ContractError::Invalid("invalid native request envelope"));
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReplyIdentity {
    version: u16,
    request_id: String,
    receiver_id: String,
    request_sha256: [u8; 32],
}

impl ReplyIdentity {
    fn new<T>(request: &Request<T>, frame: &[u8]) -> Self {
        Self {
            version: request.version,
            request_id: request.request_id.clone(),
            receiver_id: request.receiver_id.clone(),
            request_sha256: Sha256::digest(frame).into(),
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Reply<I, T> {
    identity: I,
    result: T,
}

pub fn send_request<T: Serialize>(
    stream: &mut UnixStream,
    request: &Request<T>,
    policy: ServerPolicy,
) -> Result<ReplyIdentity> {
    send_request_frame(stream, request, policy, false)
}

/// Starts a private delivery. The caller keeps its write side open for one ACK.
pub fn send_delivery_request<T: Serialize>(
    stream: &mut UnixStream,
    request: &Request<T>,
    policy: ServerPolicy,
) -> Result<ReplyIdentity> {
    send_request_frame(stream, request, policy, true)
}

fn send_request_frame<T: Serialize>(
    stream: &mut UnixStream,
    request: &Request<T>,
    policy: ServerPolicy,
    delivery: bool,
) -> Result<ReplyIdentity> {
    policy.authorize(kernel_peer(stream)?)?;
    request.validate()?;
    let frame = encode(request)?;
    if delivery {
        write_frame_bytes_bounded(
            &mut DeadlineIo::new(stream, IO_TIMEOUT),
            &frame,
            MAX_DELIVERY_FRAME,
        )?;
    } else {
        send_frame(stream, &frame)?;
    }
    Ok(ReplyIdentity::new(request, &frame))
}

/// Prove the peer's identity before allocating or consuming request bytes.
pub fn read_authorized_request<T: DeserializeOwned>(
    stream: &mut UnixStream,
    policy: PeerPolicy,
    expected_receiver_id: &str,
) -> Result<(T, ReplyIdentity)> {
    let ((), operation, identity) =
        read_authorized_role_request(stream, &[((), policy)], expected_receiver_id)?;
    Ok((operation, identity))
}

/// Matches exactly one configured role against kernel credentials before
/// reading any frame bytes. The request body cannot choose its own role.
pub fn read_authorized_role_request<T: DeserializeOwned, Role: Copy>(
    stream: &mut UnixStream,
    policies: &[(Role, PeerPolicy)],
    expected_receiver_id: &str,
) -> Result<(Role, T, ReplyIdentity)> {
    read_authorized_native_message(stream, policies, expected_receiver_id, |_| false)
}

fn matched_native_roles<Role: Copy>(
    stream: &UnixStream,
    policies: &[(Role, PeerPolicy)],
) -> Result<Vec<Role>> {
    let peer = kernel_peer(stream)?;
    let roles: Vec<_> = policies
        .iter()
        .filter_map(|(role, policy)| policy.authorize(peer).ok().map(|_| *role))
        .collect();
    if roles.is_empty() {
        return Err(ContractError::Denied("peer has no configured native role"));
    }
    Ok(roles)
}

fn read_native_message<T: DeserializeOwned, Role: Copy>(
    stream: &mut UnixStream,
    roles: Vec<Role>,
    expected_receiver_id: &str,
    is_delivery: impl FnOnce(&T) -> bool,
) -> Result<(Vec<Role>, T, ReplyIdentity)> {
    let mut reader = DeadlineIo::new(stream, IO_TIMEOUT);
    let frame = read_sized_frame(&mut reader, MAX_FRAME_BYTES)?;
    let request: Request<T> = decode(&frame)?;
    request.validate()?;
    if request.receiver_id != expected_receiver_id {
        return Err(ContractError::Denied(
            "receiver identity differs from service",
        ));
    }
    if is_delivery(&request.operation) {
        if frame.len() > MAX_DELIVERY_FRAME {
            return Err(ContractError::Invalid(
                "private delivery request exceeds frame limit",
            ));
        }
    } else {
        require_frame_eof(&mut reader)?;
    }
    let identity = ReplyIdentity::new(&request, &frame);
    Ok((roles, request.operation, identity))
}

/// Delimited first message shared by ordinary requests and private delivery.
/// Only the server's recognized delivery operation may leave the peer write
/// side open. Ordinary requests retain their strict one-frame rule.
pub fn read_authorized_native_message<T: DeserializeOwned, Role: Copy>(
    stream: &mut UnixStream,
    policies: &[(Role, PeerPolicy)],
    expected_receiver_id: &str,
    is_delivery: impl FnOnce(&T) -> bool,
) -> Result<(Role, T, ReplyIdentity)> {
    let roles = matched_native_roles(stream, policies)?;
    if roles.len() != 1 {
        return Err(ContractError::Denied("peer has no unique native role"));
    }
    let (mut roles, operation, identity) =
        read_native_message(stream, roles, expected_receiver_id, is_delivery)?;
    Ok((roles.pop().expect("one role"), operation, identity))
}

/// Variant for a local Darwin broker where one kernel-verified OS identity may
/// be configured for several roles. Every returned role matched the same
/// kernel peer credentials; Linux distinct-account deployments return one.
/// The server still enforces each role's operation permissions before any
/// read or write.
pub fn read_authorized_native_message_roles<T: DeserializeOwned, Role: Copy>(
    stream: &mut UnixStream,
    policies: &[(Role, PeerPolicy)],
    expected_receiver_id: &str,
    is_delivery: impl FnOnce(&T) -> bool,
) -> Result<(Vec<Role>, T, ReplyIdentity)> {
    let roles = matched_native_roles(stream, policies)?;
    read_native_message(stream, roles, expected_receiver_id, is_delivery)
}

pub fn send_reply<T: Serialize>(
    stream: &mut UnixStream,
    identity: &ReplyIdentity,
    result: T,
) -> Result<()> {
    send_frame(stream, &encode(&Reply { identity, result })?)
}

pub fn read_reply<T: DeserializeOwned>(
    stream: &mut UnixStream,
    identity: &ReplyIdentity,
    policy: ServerPolicy,
) -> Result<T> {
    policy.authorize(kernel_peer(stream)?)?;
    decode_reply(&read_frame(stream)?, identity)
}

pub fn send_delivery_reply<T: Serialize>(
    stream: &mut UnixStream,
    identity: &ReplyIdentity,
    result: T,
) -> Result<()> {
    let frame = encode(&Reply { identity, result })?;
    write_frame_bytes_bounded(
        &mut DeadlineIo::new(stream, IO_TIMEOUT),
        &frame,
        MAX_DELIVERY_FRAME,
    )
}

pub fn read_delivery_reply<T: DeserializeOwned>(
    stream: &mut UnixStream,
    identity: &ReplyIdentity,
    policy: ServerPolicy,
) -> Result<T> {
    policy.authorize(kernel_peer(stream)?)?;
    let frame = read_sized_frame(&mut DeadlineIo::new(stream, IO_TIMEOUT), MAX_DELIVERY_FRAME)?;
    decode_reply(&frame, identity)
}

fn decode_reply<T: DeserializeOwned>(bytes: &[u8], identity: &ReplyIdentity) -> Result<T> {
    let reply: Reply<ReplyIdentity, T> = decode(bytes)?;
    if &reply.identity != identity {
        return Err(ContractError::Invalid(
            "native reply is for another request",
        ));
    }
    Ok(reply.result)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DeliveryAck<I> {
    identity: I,
    challenge: [u8; 16],
}

/// Acknowledge only after the client's final display sink has flushed and,
/// where applicable, redacted. No further messages follow the ACK.
pub fn send_delivery_ack(
    stream: &mut UnixStream,
    identity: &ReplyIdentity,
    challenge: [u8; 16],
    policy: ServerPolicy,
) -> Result<()> {
    policy.authorize(kernel_peer(stream)?)?;
    let frame = encode(&DeliveryAck {
        identity,
        challenge,
    })?;
    write_frame_bytes_bounded(
        &mut DeadlineIo::new(stream, IO_TIMEOUT),
        &frame,
        MAX_ACK_FRAME,
    )?;
    stream.shutdown(Shutdown::Write)?;
    Ok(())
}

/// Waits for the exact connection-bound challenge while the server retains
/// its disclosure fence.
pub fn receive_delivery_ack(
    stream: &mut UnixStream,
    identity: &ReplyIdentity,
    challenge: [u8; 16],
) -> Result<()> {
    receive_delivery_ack_with_timeout(stream, identity, challenge, DISPLAY_ACK_TIMEOUT)
}

fn receive_delivery_ack_with_timeout(
    stream: &mut UnixStream,
    identity: &ReplyIdentity,
    challenge: [u8; 16],
    timeout: Duration,
) -> Result<()> {
    let frame = read_frame_bytes_bounded(&mut DeadlineIo::new(stream, timeout), MAX_ACK_FRAME)?;
    let acknowledgement: DeliveryAck<ReplyIdentity> = decode(&frame)?;
    if &acknowledgement.identity != identity || acknowledgement.challenge != challenge {
        return Err(ContractError::Invalid(
            "delivery ACK is for another request",
        ));
    }
    Ok(())
}

/// Connects without waiting on a full local listener backlog.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn connect(path: &std::path::Path) -> std::io::Result<UnixStream> {
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: zero is a valid initial value for sockaddr_un. The pathname
    // bytes below are bounded by its initialized sun_path buffer.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    let name = path.as_os_str().as_bytes();
    if name.contains(&0) || name.len() >= address.sun_path.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "native service socket path is invalid",
        ));
    }
    #[cfg(target_os = "macos")]
    {
        address.sun_len = (std::mem::offset_of!(libc::sockaddr_un, sun_path) + name.len() + 1)
            .try_into()
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "native service socket path is invalid",
                )
            })?;
    }
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (target, byte) in address.sun_path.iter_mut().zip(name) {
        *target = *byte as libc::c_char;
    }
    let length = std::mem::offset_of!(libc::sockaddr_un, sun_path) + name.len() + 1;
    // Darwin has no SOCK_NONBLOCK/SOCK_CLOEXEC socket type flags, so create a
    // plain stream socket and apply both descriptor flags explicitly.
    #[cfg(target_os = "linux")]
    let socket_type = libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC;
    #[cfg(target_os = "macos")]
    let socket_type = libc::SOCK_STREAM;
    // SAFETY: socket arguments use the platform Unix stream protocol. The
    // successful descriptor is owned by this call and closed by OwnedFd.
    let fd = unsafe { libc::socket(libc::AF_UNIX, socket_type, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    #[cfg(target_os = "macos")]
    {
        // SAFETY: fd is a live socket descriptor and F_SETFD/FD_CLOEXEC take
        // an integer flag with no pointer arguments.
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    let stream = UnixStream::from(fd);
    stream.set_nonblocking(true)?;
    // SAFETY: address and length describe the initialized pathname above.
    let status = unsafe {
        libc::connect(
            stream.as_raw_fd(),
            (&raw const address).cast(),
            length as libc::socklen_t,
        )
    };
    if status < 0 {
        return Err(io::Error::last_os_error());
    }
    stream.set_nonblocking(false)?;
    Ok(stream)
}

fn read_frame(stream: &mut UnixStream) -> Result<Vec<u8>> {
    read_frame_bytes_bounded(&mut DeadlineIo::new(stream, IO_TIMEOUT), MAX_FRAME_BYTES)
}

fn send_frame(stream: &mut UnixStream, bytes: &[u8]) -> Result<()> {
    write_frame_bytes_bounded(
        &mut DeadlineIo::new(stream, IO_TIMEOUT),
        bytes,
        MAX_FRAME_BYTES,
    )?;
    stream.shutdown(Shutdown::Write)?;
    Ok(())
}

fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes)
        .map_err(|_| ContractError::Invalid("malformed or unsupported native JSON frame"))
}

fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    struct BoundedFrame(Vec<u8>);

    impl std::io::Write for BoundedFrame {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > MAX_FRAME_BYTES - self.0.len() {
                return Err(std::io::Error::from(std::io::ErrorKind::InvalidData));
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let mut frame = BoundedFrame(Vec::new());
    serde_json::to_writer(&mut frame, value)
        .map_err(|_| ContractError::Invalid("cannot encode bounded native response"))?;
    Ok(frame.0)
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
    #[serde(deny_unknown_fields)]
    struct Operation {
        value: u64,
    }

    fn policies() -> (PeerPolicy, ServerPolicy) {
        // SAFETY: credential getters take no pointers.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        (
            PeerPolicy::synthetic_for_test(uid + 1, uid, gid).unwrap(),
            ServerPolicy::synthetic_for_test(uid, gid, uid + 1).unwrap(),
        )
    }

    fn request(value: u64) -> Request<Operation> {
        Request {
            version: VERSION,
            request_id: "0123456789abcdef0123456789abcdef".into(),
            receiver_id: "receiver:native".into(),
            operation: Operation { value },
        }
    }

    #[test]
    fn correlates_reply_with_exact_native_request_bytes() {
        let (mut client, mut service) = UnixStream::pair().unwrap();
        let (peer_policy, server_policy) = policies();
        let original = request(42);
        let id = send_request(&mut client, &original, server_policy).unwrap();
        let (operation, verified) =
            read_authorized_request::<Operation>(&mut service, peer_policy, "receiver:native")
                .unwrap();
        assert_eq!(operation, original.operation);
        assert_eq!(verified, id);
        send_reply(&mut service, &verified, 7u64).unwrap();
        assert_eq!(
            read_reply::<u64>(&mut client, &id, server_policy).unwrap(),
            7
        );

        let (mut client, mut service) = UnixStream::pair().unwrap();
        let changed = request(43);
        let wrong = ReplyIdentity::new(&changed, &encode(&changed).unwrap());
        send_reply(&mut service, &wrong, 7u64).unwrap();
        assert!(matches!(
            read_reply::<u64>(&mut client, &id, server_policy),
            Err(ContractError::Invalid(_))
        ));
    }

    #[test]
    fn checks_peers_before_io_and_rejects_invalid_frames() {
        let (mut client, mut service) = UnixStream::pair().unwrap();
        let (peer_policy, _) = policies();
        // SAFETY: credential getters take no pointers.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        let denied = PeerPolicy::for_current_service(uid + 1, gid).unwrap();
        let too_large = ((MAX_FRAME_BYTES + 1) as u32).to_be_bytes();
        client.write_all(&too_large).unwrap();
        assert!(matches!(
            read_authorized_request::<Operation>(&mut service, denied, "receiver:native"),
            Err(ContractError::Denied(_))
        ));
        assert!(matches!(
            read_authorized_request::<Operation>(&mut service, peer_policy, "receiver:native"),
            Err(ContractError::Invalid(_))
        ));

        let (mut client, mut service) = UnixStream::pair().unwrap();
        let wrong_server = ServerPolicy::for_current_client(uid + 1, gid).unwrap();
        assert!(matches!(
            send_request(&mut client, &request(42), wrong_server),
            Err(ContractError::Denied(_))
        ));
        service.set_nonblocking(true).unwrap();
        assert_eq!(
            service.read(&mut [0; 1]).unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );

        let (mut client, mut service) = UnixStream::pair().unwrap();
        let unrecognized = serde_json::json!({
            "version": VERSION,
            "request_id": "0123456789abcdef0123456789abcdef",
            "receiver_id": "receiver:native",
            "operation": {"value": 42, "unexpected": "deny"}
        });
        send_frame(&mut client, &encode(&unrecognized).unwrap()).unwrap();
        assert!(matches!(
            read_authorized_request::<Operation>(&mut service, peer_policy, "receiver:native"),
            Err(ContractError::Invalid(_))
        ));
    }

    #[test]
    fn client_reply_times_out_on_a_partial_native_frame() {
        let (mut client, mut service) = UnixStream::pair().unwrap();
        let (_, server_policy) = policies();
        let identity = send_request(&mut client, &request(42), server_policy).unwrap();
        service.write_all(&64_u32.to_be_bytes()).unwrap();
        service.write_all(b"x").unwrap();
        assert!(matches!(
            read_reply::<u64>(&mut client, &identity, server_policy),
            Err(ContractError::Io(error)) if error.kind() == std::io::ErrorKind::TimedOut
        ));
    }

    #[test]
    fn exact_peer_selects_one_configured_role_before_read() {
        let (mut client, mut service) = UnixStream::pair().unwrap();
        let (peer_policy, server_policy) = policies();
        // SAFETY: credential getters accept no pointers.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        let unmatched = PeerPolicy::synthetic_for_test(uid + 1, uid + 2, gid).unwrap();
        let identity = send_request(&mut client, &request(42), server_policy).unwrap();
        assert!(matches!(
            read_authorized_role_request::<Operation, _>(
                &mut service,
                &[(0, peer_policy), (1, peer_policy)],
                "receiver:native"
            ),
            Err(ContractError::Denied(_))
        ));
        let (role, operation, verified) = read_authorized_role_request::<Operation, _>(
            &mut service,
            &[(0, unmatched), (1, peer_policy)],
            "receiver:native",
        )
        .unwrap();
        assert_eq!(role, 1);
        assert_eq!(verified, identity);
        assert_eq!(operation.value, 42);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn darwin_configured_same_user_roles_are_all_returned_by_kernel_identity() {
        let (mut client, mut service) = UnixStream::pair().unwrap();
        let uid = unsafe { libc::geteuid() };
        let gid = unsafe { libc::getegid() };
        let policy = PeerPolicy::for_current_service(uid, gid).unwrap();
        let server_policy = ServerPolicy::for_current_client(uid, gid).unwrap();
        let identity = send_request(&mut client, &request(42), server_policy).unwrap();
        let (roles, operation, verified) = read_authorized_native_message_roles::<Operation, _>(
            &mut service,
            &[(0, policy), (1, policy)],
            "receiver:native",
            |_| false,
        )
        .unwrap();
        assert_eq!(roles, vec![0, 1]);
        assert_eq!(operation.value, 42);
        assert_eq!(verified, identity);
    }

    #[test]
    fn private_delivery_requires_both_peers_and_exact_display_challenge() {
        let (peer_policy, server_policy) = policies();
        // SAFETY: credential getters accept no pointers.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        let unrelated_client = PeerPolicy::for_current_service(uid + 1, gid).unwrap();
        let unrelated_server = ServerPolicy::for_current_client(uid + 1, gid).unwrap();
        for valid_ack in [false, true] {
            let (mut client, mut service) = UnixStream::pair().unwrap();
            let requested = request(42);
            assert!(matches!(
                send_delivery_request(&mut client, &requested, unrelated_server),
                Err(ContractError::Denied(_))
            ));
            let key = send_delivery_request(&mut client, &requested, server_policy).unwrap();
            assert!(matches!(
                read_authorized_native_message::<Operation, _>(
                    &mut service,
                    &[(0, unrelated_client)],
                    "receiver:native",
                    |_| true,
                ),
                Err(ContractError::Denied(_))
            ));
            let (_, operation, verified) = read_authorized_native_message::<Operation, _>(
                &mut service,
                &[(1, peer_policy)],
                "receiver:native",
                |_| true,
            )
            .unwrap();
            assert_eq!(operation.value, 42);
            assert_eq!(key, verified);

            let challenge = [8; 16];
            send_delivery_reply(&mut service, &verified, challenge).unwrap();
            assert!(matches!(
                read_delivery_reply::<[u8; 16]>(&mut client, &key, unrelated_server),
                Err(ContractError::Denied(_))
            ));
            assert_eq!(
                read_delivery_reply::<[u8; 16]>(&mut client, &key, server_policy).unwrap(),
                challenge
            );
            assert!(matches!(
                receive_delivery_ack_with_timeout(
                    &mut service, &verified, challenge, Duration::from_millis(45),
                ),
                Err(ContractError::Io(error)) if error.kind() == std::io::ErrorKind::TimedOut
            ));
            let acknowledgement = if valid_ack { challenge } else { [7; 16] };
            send_delivery_ack(&mut client, &key, acknowledgement, server_policy).unwrap();
            let result = receive_delivery_ack(&mut service, &verified, challenge);
            if valid_ack {
                result.unwrap();
                send_reply(&mut service, &verified, "acknowledged").unwrap();
                assert_eq!(
                    read_reply::<String>(&mut client, &key, server_policy).unwrap(),
                    "acknowledged"
                );
            } else {
                assert!(matches!(result, Err(ContractError::Invalid(_))));
            }
        }
    }
}
