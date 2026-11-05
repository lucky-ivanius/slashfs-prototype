/**
 * The sign-in check (SPEC §4.2). `proofs login` gets an OAuth access token from Clerk; the
 * client sends it as a bearer token on every call. Clerk issues these tokens as JWTs
 * (RFC 9068, `typ: at+jwt`) signed with the instance's key, so the Relayer verifies them
 * locally against CLERK_JWT_KEY without calling Clerk.
 *
 * Invites are enforced by Clerk: the instance only lets invited people sign up, so any
 * valid token from our OAuth application belongs to an invited account.
 */

import { type CryptoKey, errors, importSPKI, jwtVerify } from "jose";

import { RelayerError } from "./errors.ts";

/** Seconds of clock skew to tolerate between Clerk and the Worker. */
const CLOCK_TOLERANCE_SECONDS = 5;

const keys = new Map<string, Promise<CryptoKey>>();

/**
 * Checks the request's sign-in token and returns the Clerk user ID it was issued to.
 *
 * @throws {RelayerError} 401 if the token is missing, malformed, expired, not signed by our
 *   Clerk instance or not issued to our OAuth application; 500 if CLERK_JWT_KEY is unusable.
 */
export async function signedInUser(
  authorization: string | undefined,
  env: CloudflareBindings,
): Promise<string> {
  const token = /^Bearer (\S+)$/i.exec(authorization ?? "")?.[1];
  if (token === undefined) {
    throw notSignedIn("this call needs a sign-in token");
  }

  const key = await publicKey(env.CLERK_JWT_KEY);
  let payload;
  try {
    ({ payload } = await jwtVerify(token, key, {
      algorithms: ["RS256"],
      issuer: env.CLERK_ISSUER,
      typ: "at+jwt",
      requiredClaims: ["sub", "exp"],
      clockTolerance: CLOCK_TOLERANCE_SECONDS,
    }));
  } catch (error) {
    if (error instanceof errors.JWTExpired) {
      throw notSignedIn("the sign-in token has expired");
    }
    if (error instanceof errors.JOSEError) {
      throw notSignedIn("the sign-in token is not valid");
    }
    throw error;
  }

  // Any OAuth application on the instance gets tokens signed with the same key.
  if (payload.client_id !== env.CLERK_OAUTH_CLIENT_ID) {
    throw notSignedIn("the sign-in token was issued to a different application");
  }
  const userId = payload.sub;
  if (typeof userId !== "string" || !userId.startsWith("user_")) {
    throw notSignedIn("the sign-in token does not name a user");
  }
  return userId;
}

function notSignedIn(reason: string): RelayerError {
  return new RelayerError(401, "not_signed_in", `${reason}; run \`proofs login\``);
}

function publicKey(pem: string): Promise<CryptoKey> {
  let key = keys.get(pem);
  if (key === undefined) {
    key = importSPKI(pem, "RS256").catch((error: unknown) => {
      keys.delete(pem);
      console.error("CLERK_JWT_KEY is not a usable RS256 public key", error);
      throw new RelayerError(500, "misconfigured", "the Relayer's sign-in is not configured");
    });
    keys.set(pem, key);
  }
  return key;
}
