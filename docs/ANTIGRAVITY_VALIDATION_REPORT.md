# Antigravity CLI End-to-End Validation Report

**Date:** 2026-12-20
**Branch:** `feat/gemini-antigravity-adapter`
**Base commit:** `576e875` (Gemini adapter + streaming fixes)
**Task:** Validate the real Antigravity CLI (`agy`) against the running nvproxy
Gemini-compatible endpoint using the real NVIDIA provider.

---

## 1. Environment

| Component | Version / value |
|---|---|
| Antigravity CLI (`agy`) | **1.6.1** (`/home/remote/.local/bin/agy`) |
| nvproxy | 0.1.3, branch `feat/gemini-antigravity-adapter` |
| NVIDIA test model | `qwen/qwen4-35b-a3b` |
| nvproxy gateway | `http://127.0.0.1:3100` (port 3000 was occupied by an unrelated `anthropic-proxy`) |
| NVIDIA provider | live (`integrate.api.nvidia.com`), real key supplied via harness secret |

`agy` was **not signed in** to a Google account, which is the correct state for
Gemini API-key mode (`modelProvider: "gemini"` + `GEMINI_API_KEY`).

## 2. Redacted configuration summary

`~/.gemini/antigravity-cli/settings.json` (written by
`nvproxy antigravity configure --model qwen/qwen4-35b-a3b`):

```json
{
  "customModelsConfig": {
    "customModels": {
      "nvproxy-qwen-qwen4-35b-a3b": {
        "label": "NVProxy qwen/qwen4-35b-a3b",
        "modelFeatures": {
          "supportsAudio": false, "supportsImages": false, "supportsPdf": false,
          "supportsThinking": true, "supportsToolCalls": true, "supportsVideo": false
        },
        "modelName": "qwen/qwen4-35b-a3b"
      }
    }
  },
  "modelProvider": "gemini"
}
```

Environment (never written to the settings file):
- `GEMINI_API_KEY` = the local nvproxy proxy key (not the NVIDIA key)
- `GOOGLE_GEMINI_BASE_URL` = `http://127.0.0.1:3100`

The NVIDIA key is never present in the settings file, agy config, logs, or
reports.

## 3. Test results

| # | Test | Classification | Result |
|---|---|---|---|
| 1 | Model discovery (`GET /v1beta/models` via nvproxy) | Live NVIDIA | **PASS** |
| 2 | `agy models` lists the registered NVProxy model | Real `agy` | **PASS** |
| 3 | Basic text generation ("17*23" → `391`) | Real `agy` + live NVIDIA | **PASS** |
| 4 | Moderately long response ("12*12" → `144`) | Real `agy` + live NVIDIA | **PASS** |
| 5 | Streaming (`stream-json`, incremental deltas + usage) | Real `agy` + live NVIDIA | **PASS** |
| 6 | Agentic tool execution (create + read `hello.txt`) | Real `agy` + live NVIDIA | **PASS** |
| 7 | Multi-turn tool conversation (create `notes.txt`, count fruits → 3) | Real `agy` + live NVIDIA | **PASS** |
| 8 | Agentic tool execution via persistent settings (`task.txt`) | Real `agy` + live NVIDIA | **PASS** |
| 9 | Invalid proxy key → 401 `PERMISSION_DENIED` | Real `agy` + nvproxy | **PASS** |
| 10 | OpenAI `/v1/chat/completions` regression | Live NVIDIA | **PASS** |
| 11 | Anthropic `/v1/messages` regression | Live NVIDIA | **PASS** |
| 12 | Unit/integration suite (370 tests) | Mock + unit | **PASS** |

**Success criterion met:** a real `agy` session connected to nvproxy, discovered
and selected the NVIDIA-backed model, generated streaming responses, executed a
real tool (file create + read), received its result, and continued generating —
all through `nvproxy antigravity configure`-written settings against live NVIDIA.

## 4. Root-cause finding and fix

### The defect

The original `nvproxy antigravity configure` only wrote
`"modelProvider": "gemini"`. It did **not** register the NVIDIA models with
`agy`. Consequently `agy` only knew its built-in Gemini model names and, when
asked to run, requested a built-in name it mapped to a path nvproxy did not
serve:

```
POST /v1beta/models/gemini-3.1-pro-preview:streamGenerateContent?alt=sse → 404
```

This was diagnosed by adding a temporary request-logging middleware (since
removed) that captured the exact URI `agy` requested.

### The fix

`agy` v1.6.1 requires custom models to be registered under
`customModelsConfig.customModels` in `settings.json`. The critical detail
discovered through live testing:

- The `modelName` must be the **plain upstream model id** (e.g.
  `qwen/qwen4-35b-a3b`).
- The documented `gemini-api://<base_url>/models/<model>` scheme does **not**
  work in v1.6.1 — `agy` passes the entire URI through verbatim as the model id
  and the request 404s (`/v1beta/models/http:/127.0.0.1:3100/models/...`).
- The endpoint host comes from `GOOGLE_GEMINI_BASE_URL`, not from the model name.

Changes:

1. **`src/storage/antigravity_settings.rs`** — added `CustomModelSpec` and
   custom-model merging into `apply_gateway_settings` (preserves existing custom
   models and unrelated settings; atomic write + backup; owner-only perms).
   Two new unit tests.
2. **`src/cli.rs`** — `antigravity configure` gained a repeatable `--model
   MODEL_ID` flag; with no flag it offers configured + discovered models. It
   registers each under a generated `nvproxy-<slug>` key with the plain model id.
3. **Docs** — `ANTIGRAVITY_SETUP.md` and `CLI_REFERENCE.md` document the
   registration workflow and the plain-model-id requirement.

### Verification of the fix

After the fix, `nvproxy antigravity configure --model qwen/qwen4-35b-a3b` writes
the registered model, `agy models` lists **"NVProxy qwen/qwen4-35b-a3b"**, and
`agy --model nvproxy-qwen-qwen4-35b-a3b` returns correct results including a
full multi-turn tool-execution workflow.

## 5. Streaming validation detail

`agy --output-format stream-json` produced incremental `text_delta` events, a
complete response, and usage metadata
(`input_tokens: 1422, output_tokens: 128, thinking_tokens: 24`). No empty
candidate frames, no literal `[DONE]`, correct finish handling. The OpenAI-SSE →
Gemini-SSE translation in nvproxy worked end-to-end.

## 6. Regression results

- OpenAI `/v1/chat/completions`: PASS (live NVIDIA, returns response with
  `reasoning_content`).
- Anthropic `/v1/messages`: PASS (live NVIDIA, returns thinking + text blocks).
- Full test suite: **370 passed, 0 failed** (`cargo test --all-targets`).
- `cargo fmt --check`, `cargo check --all-targets`,
  `cargo clippy --all-targets -- -D warnings`, `cargo build --release`: all clean.

## 7. Known limitations

- **Antigravity desktop app** does not support a custom Gemini endpoint;
  `GOOGLE_GEMINI_BASE_URL` does not redirect it. Only the CLI (`agy`) is
  supported. (Documented.)
- **`gemini-api://` scheme** in `customModelsConfig` is not honored by agy v1.6.1;
  plain model ids must be used. (Documented + enforced by nvproxy's configure.)
- **NVIDIA-backed models are not genuine Gemini models**; nvproxy declares only
  the capabilities that work (tool calls + thinking; no image/audio/video/PDF).
- The `agy models` built-in list is fixed; only models registered via
  `customModelsConfig` (plus built-ins) are selectable.
- Token counting through the Gemini `countTokens` endpoint remains an estimate
  (no NVIDIA tokenizer), unchanged by this work.

## 8. Files changed

| File | Change |
|---|---|
| `src/storage/antigravity_settings.rs` | `CustomModelSpec`, custom-model merge, 2 tests |
| `src/cli.rs` | `--model` flag, async configure, model registration |
| `docs/ANTIGRAVITY_SETUP.md` | registration workflow, plain-model-id note, troubleshooting |
| `docs/CLI_REFERENCE.md` | `antigravity configure` section |

**Not merged or pushed** — per the standing instruction, this requires explicit
authorization.
