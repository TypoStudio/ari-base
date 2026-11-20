// What the server is told by its environment, read once at start. Everything that makes a start
// unsafe is refused here, before anything is opened (security review §4.5).
import net from "node:net";
import path from "node:path";

export const EXIT = { OK: 0, BOOT_FAILED: 1, CONFIG: 2, LOCKED: 3, PORT_IN_USE: 4 };

export class StartError extends Error {
  constructor(code, message, exitCode = EXIT.BOOT_FAILED) {
    super(message);
    this.code = code;
    this.exitCode = exitCode;
  }
}

const refuse = (message) => new StartError("CONFIG", message, EXIT.CONFIG);

export const isLoopback = (ip) => /^127\.\d{1,3}\.\d{1,3}\.\d{1,3}$/.test(ip) || ip === "::1";

// `env` is process.env in production. The secret is deleted from it as soon as it is read, so no
// process this one starts inherits it (S-34).
export function loadConfig(env, serverDir) {
  const secret = env.STANDALONE_JWT_SECRET || "";
  delete env.STANDALONE_JWT_SECRET;

  const dataDir = env.STANDALONE_DATA_DIR;
  if (!dataDir || !path.isAbsolute(dataDir)) throw refuse("STANDALONE_DATA_DIR must be an absolute path");

  const port = env.STANDALONE_PORT ? Number(env.STANDALONE_PORT) : 0;
  if (!Number.isInteger(port) || port < 0 || port > 65535) throw refuse("STANDALONE_PORT must be 0-65535");

  const authMode = env.AUTH_MODE || "token";
  if (authMode !== "token" && authMode !== "none") throw refuse("AUTH_MODE must be token or none");
  if (authMode === "token" && Buffer.byteLength(secret, "utf8") < 32) {
    throw refuse("STANDALONE_JWT_SECRET must be at least 32 bytes");
  }

  const bind = env.STANDALONE_BIND || "127.0.0.1";
  if (!net.isIP(bind)) throw refuse("STANDALONE_BIND must be an IP address");
  const loopback = isLoopback(bind);
  if (!loopback && authMode === "none") throw refuse("AUTH_MODE=none is refused on a non-loopback address");

  // The origin the Host and Origin checks compare with. On loopback it is derived from the port.
  let publicOrigin = null;
  if (env.STANDALONE_PUBLIC_ORIGIN) {
    const url = URL.parse(env.STANDALONE_PUBLIC_ORIGIN);
    if (!url || url.origin !== env.STANDALONE_PUBLIC_ORIGIN) throw refuse("STANDALONE_PUBLIC_ORIGIN must be an origin, like https://example.com");
    publicOrigin = url.origin;
  }
  // A public origin means a proxy in front: the API would be open to whoever reaches it.
  if (publicOrigin && authMode === "none") throw refuse("AUTH_MODE=none is refused with STANDALONE_PUBLIC_ORIGIN");
  if (!loopback && !publicOrigin?.startsWith("https://")) {
    throw refuse("a non-loopback address needs STANDALONE_PUBLIC_ORIGIN, and it must be https");
  }

  return {
    dataDir,
    secret,
    port,
    authMode,
    bind,
    publicOrigin,
    webDir: path.resolve(serverDir, env.STANDALONE_WEB_DIR || "../web/dist"),
    control: env.STANDALONE_CONTROL === "stdin",
  };
}
