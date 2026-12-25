use super::{Call, DeliveryState, Failure, Reply, Summary, decode};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{
    Request,
    client::conn::http1,
    header::{CONTENT_ENCODING, CONTENT_LENGTH, HeaderValue},
};
use hyper_util::rt::TokioIo;
use std::{
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::PathBuf,
    sync::Mutex,
    time::Instant,
};
use tokio::{
    net::UnixStream,
    runtime::{Builder, Handle, Runtime},
    sync::Notify,
};

const NONCE: &str = "ndx-request-id";
const IDENTITY: &str = "/broker/v1/identity";
const CALL: &str = "/broker/v1/call";

pub enum BrokerExecutor {
    Server(Handle),
    Worker(Mutex<Runtime>),
}
impl BrokerExecutor {
    pub fn worker() -> std::io::Result<Self> {
        Ok(Self::Worker(Mutex::new(
            Builder::new_current_thread()
                .enable_io()
                .enable_time()
                .build()?,
        )))
    }
}

pub struct BrokerClient {
    pub socket: PathBuf,
    pub expected_broker_uid: u32,
    pub executor: BrokerExecutor,
}

fn transport(_: impl std::fmt::Display) -> Failure {
    Failure::new("transport")
}
fn protocol() -> Failure {
    Failure::new("protocol")
}
fn limit() -> Failure {
    Failure::new("response_limit")
}

struct StageTimer<'a>(&'a mut Option<std::time::Duration>, Instant);
impl Drop for StageTimer<'_> {
    fn drop(&mut self) {
        *self.0 = Some(self.1.elapsed());
    }
}

impl BrokerClient {
    pub fn call(
        &self,
        call: &Call,
        max: usize,
        deadline: Instant,
        cancel: &Notify,
    ) -> Result<Reply, Failure> {
        self.call_timed(call, max, deadline, cancel, &mut [None; 4])
    }

    pub(super) fn call_timed(
        &self,
        call: &Call,
        max: usize,
        deadline: Instant,
        cancel: &Notify,
        stages: &mut super::metrics::Stages,
    ) -> Result<Reply, Failure> {
        let run = async {
            // Keep this state outside exchange so a timeout or cancellation cannot
            // discard evidence that a write may already have left the process.
            let mut delivery = DeliveryState::NotSubmitted;
            let result = tokio::select! {
                biased;
                _=cancel.notified()=>Err(Failure::new("cancelled")),
                _=tokio::time::sleep_until(deadline.into())=>Err(Failure::new("timeout")),
                r=self.exchange(call,max,deadline,&mut delivery,stages)=>r,
            };
            if Instant::now() >= deadline {
                Err(Failure::new("timeout"))
            } else {
                result
            }
            .map_err(|mut error| {
                if call.consequence == 2
                    && delivery == DeliveryState::PossiblyDelivered
                    && error.delivery != DeliveryState::RejectedBeforeDispatch
                {
                    error.delivery = delivery;
                }
                error
            })
        };
        match &self.executor {
            BrokerExecutor::Server(handle) => handle.block_on(run),
            BrokerExecutor::Worker(rt) => rt
                .lock()
                .map_err(|_| Failure::new("transport"))?
                .block_on(run),
        }
    }

    async fn connect(&self) -> Result<UnixStream, Failure> {
        let deny = || Failure::new("peer");
        let path = super::socket_path(&self.socket, self.expected_broker_uid).map_err(|e| {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                deny()
            } else {
                transport(e)
            }
        })?;
        let dir = path
            .parent()
            .ok_or_else(deny)?
            .symlink_metadata()
            .map_err(transport)?;
        if !path
            .symlink_metadata()
            .map_err(transport)?
            .file_type()
            .is_socket()
        {
            return Err(deny());
        }
        let socket = UnixStream::connect(path).await.map_err(transport)?;
        if socket.peer_cred().map_err(transport)?.uid() != self.expected_broker_uid
            || dir.uid() != self.expected_broker_uid
        {
            return Err(deny());
        }
        Ok(socket)
    }

    async fn exchange(
        &self,
        call: &Call,
        max: usize,
        deadline: Instant,
        delivery: &mut DeliveryState,
        stages: &mut super::metrics::Stages,
    ) -> Result<Reply, Failure> {
        let payload = serde_json::to_vec(call).map_err(|_| protocol())?;
        let connect = StageTimer(&mut stages[0], Instant::now());
        let socket = self.connect().await?;
        let (mut sender, driver) = http1::Builder::new()
            .max_buf_size(16384)
            .handshake(TokioIo::new(socket))
            .await
            .map_err(transport)?;
        drop(connect);
        let operation = async {
            let identity = StageTimer(&mut stages[1], Instant::now());
            let get = Request::get(IDENTITY)
                .header("host", "broker")
                .body(Full::new(Bytes::new()))
                .map_err(|_| protocol())?;
            let (nonce, summary) =
                read(sender.send_request(get).await.map_err(transport)?, 8192).await?;
            let _: Summary = serde_json::from_slice(&summary).map_err(|_| protocol())?;
            let nonce = nonce.ok_or_else(protocol)?;
            if nonce.as_bytes().is_empty()
                || nonce.as_bytes().len() > 128
                || !nonce.as_bytes().iter().all(u8::is_ascii_alphanumeric)
            {
                return Err(protocol());
            }
            drop(identity);
            let request = StageTimer(&mut stages[2], Instant::now());
            let post = Request::post(CALL)
                .header("host", "broker")
                .header("content-type", "application/json")
                .header(NONCE, nonce)
                .body(Full::new(Bytes::from(payload)))
                .map_err(|_| protocol())?;
            if Instant::now() >= deadline {
                return Err(Failure::new("timeout"));
            }
            *delivery = DeliveryState::PossiblyDelivered;
            let (_, data) = read(
                sender.send_request(post).await.map_err(transport)?,
                max.div_ceil(3) * 4 + 65536,
            )
            .await?;
            drop(request);
            let _decode = StageTimer(&mut stages[3], Instant::now());
            let reply = decode(&data, max)?;
            *delivery = DeliveryState::ResponseReceived;
            Ok(reply)
        };
        // Drive both halves in this future. Cancellation drops the fd synchronously,
        // including when a current-thread worker runtime stops polling immediately.
        tokio::pin!(operation);
        tokio::select! {
            result=&mut operation=>result,
            _=driver=>operation.await,
        }
    }
}

async fn read(
    response: hyper::Response<hyper::body::Incoming>,
    max: usize,
) -> Result<(Option<HeaderValue>, Vec<u8>), Failure> {
    let (parts, mut body) = response.into_parts();
    let h = &parts.headers;
    if h.get_all(CONTENT_ENCODING)
        .iter()
        .any(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity"))
        || h.get_all(NONCE).iter().count() > 1
    {
        return Err(protocol());
    }
    if let Some(length) = h.get(CONTENT_LENGTH)
        && length
            .to_str()
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .is_none_or(|n| n > max)
    {
        return Err(limit());
    }
    let mut data = Vec::new();
    while let Some(frame) = body.frame().await {
        let chunk = frame
            .map_err(transport)?
            .into_data()
            .map_err(|_| protocol())?;
        if chunk.len() > max - data.len() {
            return Err(limit());
        }
        data.extend_from_slice(&chunk);
    }
    if parts.status != 200 {
        if !matches!(parts.status.as_u16(), 403 | 429) {
            return Err(protocol());
        }
        let code = std::str::from_utf8(&data).map_err(|_| protocol())?.trim();
        let category = match code {
            "REPLAY" => "replay",
            "LIMIT" if parts.status == 429 => "rate_limited",
            "LIMIT" => "limit",
            "UNAVAILABLE" => "unavailable",
            "DENIED" | "TRUST" | "REVOKED" | "STALE" | "POLICY" | "SCOPE" | "SIGNATURE"
            | "ROLLBACK" | "EQUIVOCATION" | "COLLISION" => "auth_denied",
            "ENCODING" | "UNSUPPORTED" => "protocol",
            _ => return Err(protocol()),
        };
        return Err(Failure {
            category,
            wire: Some(code.to_owned()),
            // Only the slot guard and nonce check prove no dispatch.
            // DENIED can also mean that the upstream response was lost.
            delivery: match (parts.status.as_u16(), code) {
                (429, "LIMIT") | (403, "REPLAY") => DeliveryState::RejectedBeforeDispatch,
                _ => DeliveryState::NotSubmitted,
            },
        });
    }
    Ok((h.get(NONCE).cloned(), data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        os::unix::{
            fs::PermissionsExt,
            net::{UnixListener, UnixStream},
        },
        sync::Arc,
        thread,
        time::Duration,
    };

    fn request(s: &mut UnixStream) -> String {
        let mut b = Vec::new();
        while !b.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            s.read_exact(&mut byte).unwrap();
            b.push(byte[0]);
        }
        let h = String::from_utf8(b).unwrap();
        assert!(h.contains("host: broker\r\n"));
        if let Some(n) = h.lines().find_map(|l| l.strip_prefix("content-length: ")) {
            let mut payload = vec![0; n.parse().unwrap()];
            s.read_exact(&mut payload).unwrap();
            assert_eq!(
                payload,
                include_str!("fixtures/call.json").trim().as_bytes()
            );
        }
        h
    }
    fn fixture() -> (tempfile::TempDir, UnixListener, BrokerClient) {
        let d = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let socket = d.path().join("b");
        let l = UnixListener::bind(&socket).unwrap();
        let c = BrokerClient {
            socket,
            expected_broker_uid: d.path().metadata().unwrap().uid(),
            executor: BrokerExecutor::worker().unwrap(),
        };
        (d, l, c)
    }
    fn call(c: &BrokerClient, n: &Notify, ms: u64) -> Result<Reply, Failure> {
        c.call(
            &serde_json::from_str(include_str!("fixtures/call.json")).unwrap(),
            3,
            Instant::now() + Duration::from_millis(ms),
            n,
        )
    }
    #[test]
    fn fresh_origin_form_nonce_and_replay() {
        let (_dir, l, c) = fixture();
        let server = thread::spawn(move || {
            for i in 1..=2 {
                let mut s = l.accept().unwrap().0;
                assert!(request(&mut s).starts_with("GET /broker/v1/identity HTTP/1.1\r\n"));
                let data = include_str!("fixtures/identity.json");
                write!(
                    s,
                    "HTTP/1.1 200 OK\r\nNdx-Request-Id: id{i}\r\nContent-Length: {}\r\n\r\n{data}",
                    data.len()
                )
                .unwrap();
                let post = request(&mut s);
                assert!(post.starts_with("POST /broker/v1/call HTTP/1.1\r\n"));
                assert!(post.contains(&format!("ndx-request-id: id{i}\r\n")));
                let (status, data) = if i == 1 {
                    ("200 OK", include_str!("fixtures/response.json"))
                } else {
                    ("403 Forbidden", "REPLAY\n")
                };
                write!(
                    s,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{data}",
                    data.len()
                )
                .unwrap();
            }
        });
        assert_eq!(call(&c, &Notify::new(), 2000).unwrap().body, b"hi\0");
        let err = call(&c, &Notify::new(), 2000).unwrap_err();
        assert_eq!(err.category, "replay");
        assert!(!err.ambiguous());
        server.join().unwrap();
    }
    #[test]
    fn wrong_uid_writes_nothing() {
        let (_dir, l, mut c) = fixture();
        c.expected_broker_uid += 1;
        assert_eq!(call(&c, &Notify::new(), 1000).unwrap_err().category, "peer");
        l.set_nonblocking(true).unwrap();
        match l.accept() {
            Ok((mut stream, _)) => {
                stream
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                assert_eq!(stream.read(&mut [0]).unwrap(), 0);
            }
            Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::WouldBlock),
        }
    }

    #[test]
    fn rejects_socket_alias_relative_and_writable_parent() {
        use std::os::unix::fs::symlink;
        let (dir, _listener, mut c) = fixture();
        let alias = dir.path().join("alias");
        symlink(&c.socket, &alias).unwrap();
        let original = c.socket.clone();
        for path in [alias, PathBuf::from("relative")] {
            c.socket = path;
            assert_eq!(call(&c, &Notify::new(), 1000).unwrap_err().category, "peer");
        }
        c.socket = original;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o770)).unwrap();
        assert_eq!(call(&c, &Notify::new(), 1000).unwrap_err().category, "peer");
    }

    #[test]
    fn socket_path_rejects_group_writable_parent() {
        let (dir, _listener, client) = fixture();
        let check = || crate::ndx::socket_path(&client.socket, client.expected_broker_uid);
        assert!(check().is_ok());
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o775)).unwrap();
        assert_eq!(
            check().unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn declared_and_chunked_overflow() {
        for response in [
            "Content-Length: 8193\r\n\r\n".to_owned(),
            format!(
                "Transfer-Encoding: chunked\r\n\r\n2001\r\n{}\r\n0\r\n\r\n",
                "X".repeat(8193)
            ),
        ] {
            let (_dir, l, c) = fixture();
            let server = thread::spawn(move || {
                let mut s = l.accept().unwrap().0;
                request(&mut s);
                write!(s, "HTTP/1.1 200 OK\r\n{response}").unwrap();
            });
            assert_eq!(
                call(&c, &Notify::new(), 2000).unwrap_err().category,
                "response_limit"
            );
            server.join().unwrap();
        }
    }
    #[test]
    fn cancellation_and_timeout_close_stalled_socket() {
        for cancel in [true, false] {
            let (_dir, l, c) = fixture();
            let notify = Arc::new(Notify::new());
            let n = notify.clone();
            let server = thread::spawn(move || {
                let mut s = l.accept().unwrap().0;
                s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                request(&mut s);
                if cancel {
                    n.notify_one()
                }
                assert_eq!(s.read(&mut [0]).unwrap(), 0);
            });
            let r = call(&c, &notify, if cancel { 10000 } else { 150 }).unwrap_err();
            assert_eq!(r.category, if cancel { "cancelled" } else { "timeout" });
            server.join().unwrap();
        }
    }
}
