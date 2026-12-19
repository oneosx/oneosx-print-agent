/** JSON API error matching the Rust relay and the agent's error shape. */

export type ErrorCode =
  | "bad_request"
  | "payload_too_large"
  | "rate_limited"
  | "relay_offline"
  | "relay_timeout"
  | "not_found"
  | "unauthorized";

const MESSAGES: Record<ErrorCode, string> = {
  bad_request: "bad request",
  payload_too_large: "the request is too large",
  rate_limited: "rate limited",
  relay_offline: "the agent is not connected to the relay",
  relay_timeout: "the agent did not answer in time",
  not_found: "no such endpoint",
  unauthorized: "a valid relay secret is required",
};

export class ApiError extends Error {
  readonly status: number;
  readonly code: ErrorCode;

  constructor(status: number, code: ErrorCode, message: string = MESSAGES[code]) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.code = code;
  }
}

export function jsonError(error: ApiError): Response {
  const headers = new Headers({
    "content-type": "application/json",
    "cache-control": "no-store",
  });
  if (error.code === "unauthorized") headers.set("www-authenticate", "Bearer");
  return new Response(JSON.stringify({ error: { code: error.code, message: error.message } }), {
    status: error.status,
    headers,
  });
}

export function badRequest(message: string): ApiError {
  return new ApiError(400, "bad_request", message);
}

export function tooLarge(): ApiError {
  return new ApiError(413, "payload_too_large");
}

export function offline(): ApiError {
  return new ApiError(404, "relay_offline");
}

export function timeout(): ApiError {
  return new ApiError(504, "relay_timeout");
}

export function rateLimited(message: string = "too many requests"): ApiError {
  return new ApiError(429, "rate_limited", message);
}

export function notFound(): ApiError {
  return new ApiError(404, "not_found");
}

export function unauthorized(): ApiError {
  return new ApiError(401, "unauthorized");
}
