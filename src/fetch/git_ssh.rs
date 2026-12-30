// SPDX-License-Identifier: EUPL-1.2

use std::{
    any::Any,
    borrow::Cow,
    env,
    io::{
        self,
        ErrorKind,
        Read as _,
    },
    process::{
        Child,
        ChildStderr,
        ChildStdin,
        ChildStdout,
        Command,
        Stdio,
    },
    sync::mpsc::{
        self,
        Receiver,
    },
    thread,
    time::Duration,
};

use gix::{
    bstr::{
        BStr,
        BString,
    },
    url::ArgumentSafety,
};
use gix_transport::{
    Protocol,
    Service,
    client::{
        self,
        MessageKind,
        TransportWithoutIO,
        WriteMode,
        blocking_io::{
            RequestWriter,
            SetServiceResponse,
            Transport as BlockingTransport,
        },
        git::{
            ConnectMode,
            blocking_io::Connection,
        },
    },
};

use crate::render::{
    printable,
    shell_word,
};

const STDERR_LIMIT: u64 = 64 * 1024;
const STDERR_GRACE: Duration = Duration::from_millis(100);

/// ssh transport that captures child stderr so openssh warnings don't corrupt
/// live terminal frames
pub(super) fn boxed(url: gix::Url) -> Box<dyn BlockingTransport + Send> {
    let path = url.path.strip_prefix(b"/~").map_or_else(
        || url.path.clone(),
        |rest| BString::from([b"~", rest].concat()),
    );
    Box::new(SshTransport {
        url,
        path,
        connection: None,
        child: None,
    })
}

struct SshTransport {
    url:        gix::Url,
    path:       BString,
    connection: Option<Connection<SshStdout, ChildStdin>>,
    child:      Option<Child>,
}

impl TransportWithoutIO for SshTransport {
    fn to_url(&self) -> Cow<'_, BStr> {
        Cow::Owned(self.url.to_bstring())
    }

    fn connection_persists_across_multiple_requests(&self) -> bool {
        true
    }

    fn configure(&mut self, _config: &dyn Any) -> Result<(), gix::Error> {
        Ok(())
    }
}

impl BlockingTransport for SshTransport {
    fn handshake<'a>(
        &mut self,
        service: Service,
        extra_parameters: &'a [(&'a str, Option<&'a str>)],
    ) -> Result<SetServiceResponse<'_>, client::Error> {
        let mut child = prepare_ssh(&self.url, self.path.as_ref(), service)?
            .spawn()
            .map_err(client::Error::Io)?;
        let stdin = child.stdin.take().expect("ssh stdin piped");
        let stdout = child.stdout.take().expect("ssh stdout piped");
        let stderr = drain_stderr(child.stderr.take().expect("ssh stderr piped"));
        self.connection = Some(Connection::new(
            SshStdout {
                inner: stdout,
                stderr,
                got_data: false,
            },
            stdin,
            Protocol::V2,
            self.path.clone(),
            None::<(&str, _)>,
            ConnectMode::Process,
            false,
        ));
        self.child = Some(child);
        self.connection
            .as_mut()
            .expect("connection set right before handshake")
            .handshake(service, extra_parameters)
    }

    fn request(
        &mut self,
        write_mode: WriteMode,
        on_into_read: MessageKind,
        trace: bool,
    ) -> Result<RequestWriter<'_>, client::Error> {
        self.connection
            .as_mut()
            .ok_or(client::Error::MissingHandshake)?
            .request(write_mode, on_into_read, trace)
    }
}

impl Drop for SshTransport {
    fn drop(&mut self) {
        self.connection = None;
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct SshStdout {
    inner:    ChildStdout,
    stderr:   Receiver<Option<io::Error>>,
    got_data: bool,
}

impl io::Read for SshStdout {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let take_err =
            |rx: &Receiver<Option<io::Error>>| rx.recv_timeout(STDERR_GRACE).ok().flatten();
        match self.inner.read(buf) {
            Ok(0) if !self.got_data => take_err(&self.stderr).map_or(Ok(0), Err),
            Ok(count) => {
                self.got_data = true;
                Ok(count)
            },
            Err(err) => Err(take_err(&self.stderr).unwrap_or(err)),
        }
    }
}

fn drain_stderr(pipe: ChildStderr) -> Receiver<Option<io::Error>> {
    let (tx, rx) = mpsc::sync_channel(1);
    let _ = thread::spawn(move || {
        let mut captured = Vec::new();
        let mut limited = pipe.take(STDERR_LIMIT);
        let _ = limited.read_to_end(&mut captured);
        let _ = io::copy(&mut limited.into_inner(), &mut io::sink());
        let _ = tx.send(stderr_to_error(&captured));
    });
    rx
}

fn prepare_ssh(url: &gix::Url, path: &[u8], service: Service) -> Result<Command, client::Error> {
    let target = match (url.user_as_argument(), url.host_as_argument()) {
        (
            ArgumentSafety::Usable(user),
            ArgumentSafety::Usable(host) | ArgumentSafety::Dangerous(host),
        ) => format!("{user}@{host}"),
        (ArgumentSafety::Absent, ArgumentSafety::Usable(host)) => host.to_owned(),
        (ArgumentSafety::Dangerous(_), _)
        | (_, ArgumentSafety::Dangerous(_) | ArgumentSafety::Absent) => {
            return Err(client::Error::Io(io::Error::new(
                ErrorKind::InvalidInput,
                format!("invalid ssh destination in {}", url.to_bstring()),
            )));
        },
    };
    let path_str = String::from_utf8_lossy(path);
    if path_str.trim_start().starts_with('-') {
        return Err(client::Error::Io(io::Error::new(
            ErrorKind::InvalidInput,
            format!("ssh repository path '{path_str}' starts with '-'"),
        )));
    }

    let mut args = vec!["-o".to_owned(), "SendEnv=GIT_PROTOCOL".to_owned()];
    if let Some(port) = url.port {
        args.push(format!("-p{port}"));
    }
    args.extend([target, service.as_str().to_owned(), shell_word(&path_str)]);

    let mut cmd = if let Some(mut script) =
        env::var_os("GIT_SSH_COMMAND").filter(|value| !value.is_empty())
    {
        script.push(" \"$@\"");
        let mut sh = Command::new("sh");
        sh.arg("-c").arg(script).arg("_").args(args);
        sh
    } else {
        let mut ssh = Command::new(
            env::var_os("GIT_SSH")
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "ssh".into()),
        );
        ssh.args(args);
        ssh
    };
    cmd.env("GIT_PROTOCOL", "version=2")
        .env("LANG", "C")
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Ok(cmd)
}

fn stderr_to_error(raw: &[u8]) -> Option<io::Error> {
    let text = String::from_utf8_lossy(raw);
    let mut lines = text
        .lines()
        .map(|line| printable(line).trim().to_owned())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    if lines.is_empty() {
        return None;
    }
    if lines.iter().any(|line| !line.starts_with("** ")) {
        lines.retain(|line| !line.starts_with("** "));
    }
    // avoid `PermissionDenied`, which makes gix retry handshake or prompt
    Some(io::Error::other(lines.join(", ")))
}
