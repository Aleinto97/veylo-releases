//! What is fetched from others: public things, asked for slowly, and waited for where they say so. Nothing of whoever
//! runs this is told them.

use std::time::Duration;

use veylo_base::error::Result;
use veylo_base::{bail, ensure};
use veylo_http::here::Response;
use veylo_http::Client;

pub struct Web(Client);
impl Web {
    /// `name`: what these services ask every program to call itself.
    pub fn new(name: &str) -> Self {
        let client = Client::builder()
            .user_agent(name)
            .read_timeout(Duration::from_secs(180));
        Self(client.build())
    }
    /// What stands there, for whoever reads it as it comes.
    pub fn open(&self, url: &str) -> Result<Response> {
        Ok(self.0.get(url).send_here()?.error_for_status()?)
    }
    /// What stands there. Where nobody answers, or not now, it is asked for again after each of these pauses.
    pub fn get(&self, url: &str, pauses: &[u64]) -> Result<Vec<u8>> {
        self.ask(url, &[], None, pauses)
    }
    /// The same with a question that is posted as a form is.
    pub fn ask(
        &self,
        url: &str,
        form: &[(&str, &str)],
        accept: Option<&str>,
        pauses: &[u64],
    ) -> Result<Vec<u8>> {
        let short = url.split('?').next().unwrap_or(url);
        let mut pauses = pauses.iter().copied();
        loop {
            let mut request = match form {
                [] => self.0.get(url),
                form => self.0.post(url).form(form),
            };
            if let Some(accept) = accept {
                request = request.header("accept", accept);
            }
            let (why, asked) = match request.send_here() {
                Ok(answer) => {
                    let status = answer.status();
                    if status.is_success() {
                        match answer.bytes() {
                            Ok(bytes) => return Ok(bytes),
                            Err(why) => (why.to_string(), None),
                        }
                    } else {
                        let later = answer.headers().get("retry-after");
                        let later =
                            later.and_then(|later| later.to_str().ok()?.parse::<u64>().ok());
                        let code = status.as_u16();
                        ensure!(
                            !matches!(code, 400 | 401 | 403 | 404 | 410),
                            "{short}: {code}"
                        );
                        (code.to_string(), later)
                    }
                }
                Err(why) => (why.to_string(), None),
            };
            let Some(pause) = pauses.next() else {
                bail!("{short}: {why}, and nobody answers");
            };
            let pause = asked.unwrap_or(pause).max(pause);
            println!("  {short}: {why}; again in {pause} s");
            std::thread::sleep(Duration::from_secs(pause));
        }
    }
}
