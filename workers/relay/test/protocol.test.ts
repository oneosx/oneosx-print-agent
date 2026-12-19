import { describe, expect, it } from "vitest";

import {
  agentIdFromSecret,
  decodeBase64Url,
  encodeBase64Url,
  isAgentId,
  isJsonObject,
  requestFrame,
} from "../src/protocol";

const SECRET = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";
const AGENT_ID = "mIUHMdpD1aeqtGJ7kxHMgA";

describe("relay protocol", () => {
  it("derives the agent id from the shared test vector", async () => {
    expect(await agentIdFromSecret(SECRET)).toBe(AGENT_ID);
    expect(isAgentId(AGENT_ID)).toBe(true);
  });

  it("rejects malformed secrets and ids", async () => {
    for (const secret of [
      "",
      "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHg",
      "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=",
      "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh+",
      "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8A",
      "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh9",
    ]) {
      expect(await agentIdFromSecret(secret), secret).toBeNull();
    }
    for (const id of [
      "",
      "mIUHMdpD1aeqtGJ7kxHMg",
      "mIUHMdpD1aeqtGJ7kxHMgA=",
      "mIUHMdpD1aeqtGJ7kxHMg+",
      "../../../../etc/passwd",
      "mIUHMdpD1aeqtGJ7kxHMgAA",
    ]) {
      expect(isAgentId(id), id).toBe(false);
    }
  });

  it("round-trips canonical base64url", () => {
    const bytes = new Uint8Array(Array.from({ length: 32 }, (_, index) => index));
    expect(encodeBase64Url(bytes)).toBe(SECRET);
    expect(decodeBase64Url(SECRET)).toEqual(bytes);
    expect(decodeBase64Url(`${SECRET}=`)).toBeNull();
    expect(decodeBase64Url("AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh9")).toBeNull();
  });

  it("accepts exactly one JSON object", () => {
    for (const valid of ["{}", " { \"a\": { \"b\": [1, 2, null] } }\n", '{"v":1}']) {
      expect(isJsonObject(valid), valid).toBe(true);
    }
    for (const invalid of ["", "not json", "[1, 2]", "null", '"text"', '{"a": 1} trailing']) {
      expect(isJsonObject(invalid), invalid).toBe(false);
    }
  });

  it("builds a request frame with the raw envelope", () => {
    expect(requestFrame("7", '{"v":1}')).toBe(
      '{"type":"request","id":"7","envelope":{"v":1}}',
    );
  });
});
