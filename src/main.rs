use alexa_sdk::Request as AlexaRequest;
use alexa_sdk::Response as AlexaResponse;
use lambda_runtime::{service_fn, Error, LambdaEvent};
use reqwest::Client;
use serde_json::json;
use std::env;
use std::time::Duration;
use tracing::{error, info, warn};

/// Timeout for the background POST to OpenClaw.
const OPENCLAW_TIMEOUT: Duration = Duration::from_secs(30);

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
            .timeout(OPENCLAW_TIMEOUT)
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
        .without_time()
        .init();

    let config = Config::from_env()?;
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
        IntentType::None => handle_launch(),
        IntentType::Help => handle_help(),
        IntentType::Cancel | IntentType::Stop => handle_stop(),
        IntentType::Fallback => handle_fallback(),

        IntentType::User(ref name) => match name.as_str() {
            "CommandIntent" | "SendIntent" => handle_command(request, config, name).await,
            other => {
                warn!(intent = other, "Unknown user intent");
                speak("I don't know how to handle that intent.", true)
            }
        },

        _ => AlexaResponse::end(),
    }
}

// ---------------------------------------------------------------------------
// Built-in intent handlers
// ---------------------------------------------------------------------------

fn handle_launch() -> AlexaResponse {
    speak(
        "Melody Claw is ready. Say a command to send it.",
        false,
    )
}

fn handle_help() -> AlexaResponse {
    speak(
        "Say 'ask melody claw' followed by your command. \
         The response will come through your other channels.",
        false,
    )
}

fn handle_stop() -> AlexaResponse {
    speak("Goodbye.", true)
}

fn handle_fallback() -> AlexaResponse {
    speak(
        "I didn't catch that. Try saying 'ask melody claw' followed by your command.",
        false,
    )
}

// ---------------------------------------------------------------------------
// Async command handler — fire to OpenClaw, respond to Alexa immediately
// ---------------------------------------------------------------------------

async fn handle_command(request: &AlexaRequest, config: &Config, intent: &str) -> AlexaResponse {
    let command = match request.slot_value("command") {
        Some(val) if !val.is_empty() => val,
        _ => return speak("I didn't hear a command. Please try again.", false),
    };

    info!(intent = intent, command = %command, "Firing async command");

    let url = format!("{}/v1/chat/completions", config.openclaw_url);
    let body = json!({
        "model": "default",
        "messages": [
            {
                "role": "system",
                "content": "You are Melody Claw, an assistant receiving voice commands via Alexa. \
                           Process the command and send the result to the user's Telegram."
            },
            {
                "role": "user",
                "content": command
            }
        ],
        "max_tokens": 1000
    });

    // Fire the request in a background task. We don't wait for it —
    // Alexa gets an immediate "Sent" response.
    let client = config.client.clone();
    let token = config.openclaw_token.clone();
    tokio::spawn(async move {
        match client
            .post(&url)
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await
        {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    info!("Background OpenClaw call succeeded");
                } else {
                    let text = resp.text().await.unwrap_or_default();
                    error!(status = %status, body = %text, "Background OpenClaw call failed");
                }
            }
            Err(e) => error!(error = %e, "Background HTTP request failed"),
        }
    });

    speak("Sent.", true)
}

// ---------------------------------------------------------------------------
// Response builder
// ---------------------------------------------------------------------------

fn speak(text: &str, end_session: bool) -> AlexaResponse {
    AlexaResponse::new(end_session)
        .speech(alexa_sdk::response::Speech::plain(text))
}
