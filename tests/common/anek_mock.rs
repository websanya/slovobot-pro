use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

pub struct AnekMock {
    pub base_url: String,
    task: JoinHandle<()>,
}

impl AnekMock {
    pub async fn start(responses: &[(&'static str, u16, &'static str)]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let responses = responses.to_vec();
        let task = tokio::spawn(async move {
            for (path, status, body) in responses {
                let (stream, _) = listener.accept().await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut line = String::new();
                stream.read_line(&mut line).await.unwrap();
                let target = line
                    .strip_prefix("GET ")
                    .and_then(|line| line.split_whitespace().next())
                    .unwrap();
                if let Some(prefix) = path.strip_suffix('*') {
                    assert!(target.starts_with(prefix), "unexpected path: {target}");
                } else {
                    assert_eq!(target, path);
                }

                let mut user_agent = false;
                loop {
                    line.clear();
                    assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':')
                        && name.eq_ignore_ascii_case("user-agent")
                    {
                        let expected = concat!(
                            "slovobot-pro/",
                            env!("CARGO_PKG_VERSION"),
                            " (+https://github.com/websanya/slovobot-pro)"
                        );
                        assert_eq!(value.trim(), expected);
                        user_agent = true;
                    }
                }
                assert!(user_agent);
                let header = format!(
                    "HTTP/1.1 {status} Fixture\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(header.as_bytes()).await.unwrap();
                stream.write_all(body.as_bytes()).await.unwrap();
            }
        });
        Self { base_url, task }
    }

    pub async fn finish(mut self) {
        tokio::time::timeout(Duration::from_secs(5), &mut self.task)
            .await
            .expect("all upstream fixture requests arrived")
            .unwrap();
    }
}

impl Drop for AnekMock {
    fn drop(&mut self) {
        self.task.abort();
    }
}
