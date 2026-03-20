use alexa_sdk::Request as AlexaRequest;
use alexa_sdk::Response as AlexaResponse;
use lambda_runtime::{service_fn, Error, LambdaEvent};
use reqwest::Client;
use serde_json::{json, Value};
use std::env;
use std::time::Duration;
use tracing::{error, info, warn};

/// Timeout for sync (CommandIntent) calls — 7s to stay under Alexa's 8s cap.
const SYNC_TIMEOUT: Duration = Duration::from_secs(7);

/// Timeout for async (SendIntent) calls — fire-and-forget, 5s is generous.
const ASYNC_TIMEOUT: Duration = Duration::from_secs(5);

struct Config {
    openclaw_url: String,
    openclaw_token: String,
    client: Client,
}

impl Config {
    fn from_env() -> Result<Self, Error> {
        let openclaw_url =
            env::var("OPENCLAW_URL").map_err(|_| "OPENCLAW_URL env var not set")?;
        let openclaw_token =
            env::var("OPENCLAW_TOKEN").map_err(|_| "OPENCLAW_TOKEN env var not set")?;

        let client = Client::builder()
            .timeout(SYNC_TIMEOUT)
            .build()
            .map_err(|e| format!("Failed to build HTTP client: {e}"))?;

        Ok(Config {
            openclaw_url,
            openclaw_token,
            client,
        })
    }
}

#[tokio::main]
async fn main() -> Result<(), Error> {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .without_time() // CloudWatch adds timestamps
        .init();

    let config = Config::from_env()?;
    // Leak to get 'static lifetime — fine for Lambda, one allocation per cold start.
    let config: &'static Config = Box::leak(Box::new(config));

    lambda_runtime::run(service_fn(move |event: LambdaEvent<AlexaRequest>| async move {
        handler(event, config).await
    }))
    .await
}

async fn handler(
    event: LambdaEvent<AlexaRequest>,
    config: &Config,
) -> Result<AlexaResponse, Error> {
    let (request, ctx) = event.into_parts();
    info!(request_id = %ctx.request_id, "Alexa request received");

    let response = route_request(&request, config).await;
    Ok(response)
}

async fn route_request(request: &AlexaRequest, config: &Config) -> AlexaResponse {
    use alexa_sdk::request::IntentType;

    match request.intent() {
        // LaunchRequest — user said "Alexa, open open claw"
        IntentType::None => handle_launch(),

        // Built-in intents
        IntentType::Help => handle_help(),
        IntentType::Cancel | IntentType::Stop => handle_stop(),
        IntentType::Fallback => handle_fallback(),

        // Custom intents
        IntentType::User(ref name) => match name.as_str() {
            "CommandIntent" => handle_command(request, config).await,
            "SendIntent" => handle_send(request, config).await,
            other => {
                warn!(intent = other, "Unknown user intent");
                speak("I don't know how to handle that intent.", true)
            }
        },

        // Anything else (SessionEndedRequest, etc.)
        _ => AlexaResponse::end(),
    }
}

// ---------------------------------------------------------------------------
// Built-in intent handlers
// ---------------------------------------------------------------------------

fn handle_launch() -> AlexaResponse {
    speak(
        "Open Claw is ready. You can say: ask a question, or send a command.",
        false,
    )
}

fn handle_help() -> AlexaResponse {
    speak(
        "Say 'ask open claw' followed by a question for a response, \
         or 'ask open claw to send' followed by a command to fire it off.",
        false,
    )
}

fn handle_stop() -> AlexaResponse {
    speak("Goodbye.", true)
}

fn handle_fallback() -> AlexaResponse {
    speak(
        "I didn't catch that. Try saying 'ask open claw' followed by your command.",
        false,
    )
}

// ---------------------------------------------------------------------------
// CommandIntent — sync: call OpenClaw chat completions, speak the reply
// ---------------------------------------------------------------------------

async fn handle_command(request: &AlexaRequest, config: &Config) -> AlexaResponse {
    let command = match request.slot_value("command") {
        Some(val) if !val.is_empty() => val,
        _ => return speak("I didn't hear a command. Please try again.", false),
    };

    info!(intent = "CommandIntent", command = %command, "Sync request");

    let url = format!("{}/v1/chat/completions", config.openclaw_url);
    let body = json!({
        "model": "default",
        "messages": [
            {
                "role": "user",
                "content": command
            }
        ],
        "max_tokens": 300
    });

    match call_openclaw(&config.client, &url, &body, &config.openclaw_token, SYNC_TIMEOUT).await {
        Ok(response_text) => {
            let reply = extract_chat_reply(&response_text);
            info!(reply_len = reply.len(), "Sync response received");
            speak(&reply, true)
        }
        Err(e) => {
            error!(error = %e, "Sync call to OpenClaw failed");
            speak("Sorry, I couldn't reach Open Claw right now.", true)
        }
    }
}

// ---------------------------------------------------------------------------
// SendIntent — async: fire command to OpenClaw webhook, confirm immediately
// ---------------------------------------------------------------------------

async fn handle_send(request: &AlexaRequest, config: &Config) -> AlexaResponse {
    let command = match request.slot_value("command") {
        Some(val) if !val.is_empty() => val,
        _ => return speak("I didn't hear a command to send. Please try again.", false),
    };

    info!(intent = "SendIntent", command = %command, "Async request");

    let url = format!("{}/hooks/agent", config.openclaw_url);
    let body = json!({
        "source": "alexa",
        "command": command
    });

    match call_openclaw(&config.client, &url, &body, &config.openclaw_token, ASYNC_TIMEOUT).await {
        Ok(_) => {
            info!("Async command sent successfully");
            speak("Done, sent to Open Claw.", true)
        }
        Err(e) => {
            error!(error = %e, "Async call to OpenClaw failed");
            speak("Sorry, I couldn't send that to Open Claw.", true)
        }
    }
}

// ---------------------------------------------------------------------------
// HTTP helpers
// ---------------------------------------------------------------------------

async fn call_openclaw(
    client: &Client,
    url: &str,
    body: &Value,
    token: &str,
    timeout: Duration,
) -> Result<String, String> {
    let resp = client
        .post(url)
        .timeout(timeout)
        .header("Authorization", format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .json(body)
        .send()
        .await
        .map_err(|e| format!("HTTP request failed: {e}"))?;

    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| format!("Failed to read response body: {e}"))?;

    if !status.is_success() {
        return Err(format!("OpenClaw returned {status}: {text}"));
    }

    Ok(text)
}

/// Extract the assistant's reply from an OpenAI-compatible chat completions response.
fn extract_chat_reply(body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        if let Some(content) = v["choices"][0]["message"]["content"].as_str() {
            let trimmed = content.trim();
            if !trimmed.is_empty() {
                return truncate_for_speech(trimmed);
            }
        }
    }
    "Open Claw responded, but I couldn't parse the answer.".to_string()
}

/// Alexa has a ~8000 character limit for SSML/speech. Truncate long responses.
fn truncate_for_speech(text: &str) -> String {
    const MAX_CHARS: usize = 6000;
    if text.len() <= MAX_CHARS {
        text.to_string()
    } else {
        // Find last sentence boundary before the limit
        let truncated = &text[..MAX_CHARS];
        let cut_at = truncated
            .rfind(". ")
            .or_else(|| truncated.rfind(".\n"))
            .or_else(|| truncated.rfind(". "))
            .map(|i| i + 1)
            .unwrap_or(MAX_CHARS);
        format!("{}... Response was truncated.", &text[..cut_at])
    }
}

// ---------------------------------------------------------------------------
// Response builder
// ---------------------------------------------------------------------------

fn speak(text: &str, end_session: bool) -> AlexaResponse {
    AlexaResponse::new(end_session)
        .speech(alexa_sdk::response::Speech::plain(text))
}
