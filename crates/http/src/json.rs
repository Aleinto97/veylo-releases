//! JSON in requests and answers.

use crate::{header, RequestBuilder, Response};
use veylo_base::error::{Context, Result};
use veylo_base::json::{from_slice, Value};

/// A request that says `v`.
pub fn tell(request: RequestBuilder, v: &Value) -> RequestBuilder {
    let request = request.header(header::CONTENT_TYPE, "application/json");
    request.body(v.to_string())
}
/// What an answer says. (The error is an [`crate::Error`] where the line was the reason.)
pub async fn read(response: Response) -> Result<Value> {
    let bytes = response.bytes().await?;
    from_slice(&bytes).context("an answer that is no JSON")
}
