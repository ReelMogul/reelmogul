// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

// Local stand-in for real AI providers (Anthropic + Google Gemini API wire
// shapes) so first-run setup can be driven end to end without network or
// spend. Point the server at it with REELMOGUL_ANTHROPIC_BASE_URL and
// REELMOGUL_GOOGLE_BASE_URL.

import fs from "node:fs";
import http from "node:http";
import type { AddressInfo } from "node:net";

export interface RecordedRequest {
  method: string;
  path: string;
  headers: http.IncomingHttpHeaders;
  body: string;
}

export interface MockProviders {
  url: string;
  requests: RecordedRequest[];
  close: () => Promise<void>;
}

/** A Google key whose project has billing off: listing works, images fail. */
export const BILLING_OFF_KEY = "AIzaBillingOffKey12345";

export const MOCK_LOGLINE =
  "A lighthouse keeper learns her beam has been answering a ship lost fifty years ago.";

export async function startMockProviders(framePngPath: string): Promise<MockProviders> {
  const frame = fs.readFileSync(framePngPath).toString("base64");
  const requests: RecordedRequest[] = [];

  const server = http.createServer((req, res) => {
    let body = "";
    req.on("data", (c) => (body += c));
    req.on("end", () => {
      const path = (req.url ?? "").split("?")[0];
      requests.push({ method: req.method ?? "", path, headers: req.headers, body });
      const send = (status: number, payload: unknown) => {
        res.writeHead(status, { "content-type": "application/json" });
        res.end(JSON.stringify(payload));
      };

      // Anthropic
      if (req.method === "GET" && path === "/v1/models") {
        if (req.headers["x-api-key"] === "sk-ant-api03-bad") {
          return send(401, { type: "error", error: { type: "authentication_error", message: "invalid x-api-key" } });
        }
        return send(200, {
          data: [
            {
              id: "claude-opus-5-5",
              type: "model",
              display_name: "Claude Opus 5.5",
              capabilities: { structured_outputs: { supported: true }, image_input: { supported: true } },
            },
          ],
          has_more: false,
        });
      }
      if (req.method === "POST" && path === "/v1/messages") {
        return send(200, {
          model: "claude-opus-5-5",
          stop_reason: "end_turn",
          content: [{ type: "text", text: MOCK_LOGLINE }],
          usage: { input_tokens: 42, output_tokens: 24 },
        });
      }

      // Google Gemini API (Interactions)
      if (req.method === "GET" && path === "/v1beta/models") {
        return send(200, {
          models: [
            { name: "models/gemini-nano-banana-3" },
            { name: "models/gemini-omni-1.2-flash" },
            { name: "models/gemini-3.8-flash-tts" },
            { name: "models/lyria-3.5" },
          ],
        });
      }
      if (req.method === "POST" && path === "/v1beta/interactions" && req.headers["x-goog-api-key"] === BILLING_OFF_KEY) {
        return send(400, {
          error: { message: "Image generation requires billing to be enabled on this project." },
        });
      }
      // Video renders stay in progress forever, so a test can watch and
      // cancel paid work that is still running at the provider.
      if (req.method === "POST" && path === "/v1beta/interactions" && body.includes('"type":"video"')) {
        return send(200, { id: "int_video", status: "in_progress", object: "interaction" });
      }
      if (req.method === "GET" && path === "/v1beta/interactions/int_video") {
        return send(200, { id: "int_video", status: "in_progress", object: "interaction" });
      }
      if (req.method === "POST" && path === "/v1beta/interactions") {
        return send(200, {
          id: "int_frame",
          status: "completed",
          object: "interaction",
          steps: [
            { type: "model_output", content: [{ type: "image", mime_type: "image/png", data: frame }] },
          ],
        });
      }

      send(404, { error: { message: `mock: no route for ${req.method} ${path}` } });
    });
  });

  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address() as AddressInfo;
  return {
    url: `http://127.0.0.1:${port}`,
    requests,
    close: () => new Promise<void>((resolve) => server.close(() => resolve())),
  };
}
