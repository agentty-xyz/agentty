//! Validated greeting request shared by live provider checks.

use std::io::{self, Write};

use ag_harness::OutputSchema;
use ag_harness::model::{ModelClient, ModelRequest, ReasoningEffort};
use serde_json::{Value, json};

use crate::DynError;

/// Requests and prints the validated greeting shared by provider checks.
pub(crate) async fn request(client: ModelClient, provider_name: &str) -> Result<(), DynError> {
    send(client, greeting()?, provider_name).await
}

/// Requests and prints the validated greeting at `effort`, for providers
/// that take a reasoning effort.
pub(crate) async fn request_with_effort(
    client: ModelClient,
    provider_name: &str,
    effort: ReasoningEffort,
) -> Result<(), DynError> {
    send(
        client,
        greeting()?.with_model_reasoning_effort(effort),
        provider_name,
    )
    .await
}

/// Returns the greeting request, whose answer must be `hello`.
fn greeting() -> Result<ModelRequest, DynError> {
    let schema = json!({
        "type": "object",
        "properties": {
            "message": {
                "type": "string",
                "const": "hello"
            }
        },
        "required": ["message"],
        "additionalProperties": false
    });

    Ok(ModelRequest::new(
        "Return a JSON greeting with the message set to hello.",
        OutputSchema::new(schema)?,
    ))
}

async fn send(
    client: ModelClient,
    request: ModelRequest,
    provider_name: &str,
) -> Result<(), DynError> {
    let response = client.complete(request).await?;

    write_output(response.output(), provider_name)?;

    Ok(())
}

fn write_output(output: Option<&Value>, provider_name: &str) -> Result<(), io::Error> {
    let output = output.ok_or_else(|| {
        io::Error::other(format!("{provider_name} returned an unexpected tool call"))
    })?;
    writeln!(io::stdout().lock(), "{output}")
}
