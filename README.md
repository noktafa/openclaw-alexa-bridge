# openclaw-alexa-bridge

AWS Lambda (Rust) bridge between Amazon Alexa Echo Dot and OpenClaw. Voice commands reach OpenClaw via Cloudflare Tunnel; responses are spoken back.

## Architecture

```
Echo Dot → Alexa Cloud → Custom Skill → Lambda (Rust, eu-west-1) → Cloudflare Tunnel → OpenClaw (localhost:18789)
```

Two intents:

- **CommandIntent** (sync) — "Alexa, ask open claw to check system status" → calls `/v1/chat/completions`, speaks the response
- **SendIntent** (async) — "Alexa, ask open claw to send deploy the app" → calls `/hooks/agent`, says "Done, sent to OpenClaw"

## Prerequisites

- [Rust](https://rustup.rs/) + [cargo-lambda](https://www.cargo-lambda.info/)
- AWS CLI configured with `eu-west-1` region
- Amazon Developer account (for Alexa skill)
- [cloudflared](https://developers.cloudflare.com/cloudflare-one/connections/connect-networks/downloads/) installed
- OpenClaw running on `localhost:18789`

## Build

```bash
# Install cargo-lambda (one-time)
cargo install cargo-lambda

# Build for ARM64 Lambda
cargo lambda build --release --arm64
```

The bootstrap binary will be at `target/lambda/openclaw-alexa-bridge/bootstrap`.

## Deploy Lambda

### 1. Create IAM role

```bash
aws iam create-role \
  --role-name openclaw-alexa-lambda \
  --assume-role-policy-document '{
    "Version": "2012-10-17",
    "Statement": [{
      "Effect": "Allow",
      "Principal": {"Service": "lambda.amazonaws.com"},
      "Action": "sts:AssumeRole"
    }]
  }'

aws iam attach-role-policy \
  --role-name openclaw-alexa-lambda \
  --policy-arn arn:aws:iam::aws:policy/service-role/AWSLambdaBasicExecutionRole
```

### 2. Package and create function

```bash
# Package
cd target/lambda/openclaw-alexa-bridge
zip bootstrap.zip bootstrap

# Create function (replace ACCOUNT_ID)
aws lambda create-function \
  --function-name openclaw-alexa-bridge \
  --runtime provided.al2023 \
  --architectures arm64 \
  --handler bootstrap \
  --role arn:aws:iam::ACCOUNT_ID:role/openclaw-alexa-lambda \
  --zip-file fileb://bootstrap.zip \
  --timeout 8 \
  --memory-size 128 \
  --region eu-west-1 \
  --environment "Variables={OPENCLAW_URL=https://your-tunnel.trycloudflare.com,OPENCLAW_TOKEN=your-token}"
```

### 3. Add Alexa trigger

```bash
aws lambda add-permission \
  --function-name openclaw-alexa-bridge \
  --statement-id alexa-skill \
  --action lambda:InvokeFunction \
  --principal alexa-appkit.amazon.com \
  --event-source-token amzn1.ask.skill.YOUR_SKILL_ID \
  --region eu-west-1
```

## Create Alexa Skill

1. Go to [Alexa Developer Console](https://developer.amazon.com/alexa/console/ask)
2. **Create Skill** → Name: "Open Claw" → Locale: English (US) → Custom → Provision your own
3. **Invocation** → Set invocation name to `open claw`
4. **JSON Editor** → Paste contents of `interaction-model/en-US.json`
5. **Build Model**
6. **Endpoint** → AWS Lambda ARN → paste the Lambda function ARN
7. **Save Endpoints**

## Cloudflare Tunnel

### Quick tunnel (development)

```bash
cloudflared tunnel --url http://localhost:18789
```

This gives a temporary `*.trycloudflare.com` URL. Update the Lambda's `OPENCLAW_URL` env var each time it changes.

### Named tunnel (production)

```bash
cloudflared tunnel create openclaw
cloudflared tunnel route dns openclaw openclaw.yourdomain.com
cloudflared tunnel run openclaw --url http://localhost:18789
```

Then set `OPENCLAW_URL=https://openclaw.yourdomain.com` in Lambda.

## Environment Variables

| Variable | Description | Example |
|----------|-------------|---------|
| `OPENCLAW_URL` | Cloudflare Tunnel base URL (no trailing slash) | `https://abc123.trycloudflare.com` |
| `OPENCLAW_TOKEN` | Bearer token for OpenClaw auth | `sk-...` |

## Update Lambda

```bash
cargo lambda build --release --arm64
cd target/lambda/openclaw-alexa-bridge && zip bootstrap.zip bootstrap

aws lambda update-function-code \
  --function-name openclaw-alexa-bridge \
  --zip-file fileb://bootstrap.zip \
  --region eu-west-1
```

## Local Testing

```bash
# Terminal 1: start local Lambda emulator
cargo lambda watch

# Terminal 2: invoke with sample Alexa request
cargo lambda invoke --data-ascii '{
  "version": "1.0",
  "session": {"new": true, "sessionId": "test", "application": {"applicationId": "test"}},
  "request": {
    "type": "IntentRequest",
    "intent": {
      "name": "CommandIntent",
      "slots": {
        "command": {"name": "command", "value": "what time is it"}
      }
    }
  },
  "context": {"System": {"device": {}, "application": {"applicationId": "test"}}}
}'
```

## Testing Voice Commands

- "Alexa, open open claw" → Launch greeting
- "Alexa, ask open claw to what time is it" → Sync response from OpenClaw
- "Alexa, ask open claw to send check servers" → "Done, sent to Open Claw"
- "Alexa, ask open claw for help" → Usage instructions

## Notes

- Rust Lambda cold starts are ~10-50ms — well within Alexa's 8s limit
- Quick tunnels change URL on restart; use named tunnels for production
- `AMAZON.SearchQuery` requires at least one carrier word before the slot — this is an Alexa platform constraint
- All errors become spoken error messages (the Lambda never returns an error to Alexa)
