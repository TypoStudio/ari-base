// IST-86-1 spike: a tiny S3-compatible endpoint backed by the local disk, mounted in the same
// Node process as the api. The api keeps using @aws-sdk/client-s3 unchanged — it is simply
// pointed here with S3_ENDPOINT / S3_PUBLIC_ENDPOINT = http://127.0.0.1:<port>/_s3.
//
// Covered: path-style PutObject, GetObject (+ response-content-* overrides), HeadObject,
// DeleteObject, DeleteObjects (POST ?delete) and ListObjectsV2 — the calls fileService,
// pluginService, orgService and authService make. Every request must carry a valid SigV4
// signature (presigned query or Authorization header) for the configured key pair, except
// unsigned GETs under upload/editor-images/ (the AWS bucket policy makes that prefix public-read).
//
// Not covered (spike scope): aws-chunked streaming uploads, multipart uploads, versioning.
const fsp = require("fs/promises");
const path = require("path");
const crypto = require("crypto");

const PUBLIC_READ_PREFIX = "upload/editor-images/";

function createLocalS3({ root, accessKeyId, secretAccessKey, region, apiRequire }) {
  const { SignatureV4 } = apiRequire("@smithy/signature-v4");
  const { Hash } = apiRequire("@smithy/hash-node");
  const signer = new SignatureV4({
    credentials: { accessKeyId, secretAccessKey },
    region,
    service: "s3",
    sha256: Hash.bind(null, "sha256"),
    uriEscapePath: false, // S3 signs the already-encoded path as-is
    applyChecksum: false,
  });

  const objectsRoot = path.join(root, "objects");
  const metaRoot = path.join(root, "meta");

  // Resolve bucket/key to a path inside root; refuse anything that escapes it.
  function filePaths(bucket, key) {
    const obj = path.resolve(objectsRoot, bucket, key);
    const meta = path.resolve(metaRoot, bucket, key + ".json");
    if (!obj.startsWith(path.resolve(objectsRoot) + path.sep) || !meta.startsWith(path.resolve(metaRoot) + path.sep)) {
      return null;
    }
    return { obj, meta };
  }

  function sendError(res, status, code, message) {
    res.status(status).type("application/xml").send(
      `<?xml version="1.0" encoding="UTF-8"?><Error><Code>${code}</Code><Message>${message || code}</Message></Error>`
    );
  }

  function parseAmzDate(s) {
    const m = /^(\d{4})(\d{2})(\d{2})T(\d{2})(\d{2})(\d{2})Z$/.exec(s || "");
    return m ? new Date(Date.UTC(+m[1], +m[2] - 1, +m[3], +m[4], +m[5], +m[6])) : null;
  }

  // Rebuild the request the SDK signed and compare signatures (constant time).
  async function verify(req, rawPath, body) {
    const host = req.headers.host;
    const query = {};
    for (const [k, v] of new URLSearchParams(req.originalUrl.split("?")[1] || "")) query[k] = v;

    if (query["X-Amz-Signature"]) {
      const given = query["X-Amz-Signature"];
      const date = parseAmzDate(query["X-Amz-Date"]);
      const expires = Number(query["X-Amz-Expires"]);
      if (!date || !expires) return false;
      if (Date.now() > date.getTime() + expires * 1000) return false;
      if (!String(query["X-Amz-Credential"] || "").startsWith(accessKeyId + "/")) return false;
      const signedHeaders = String(query["X-Amz-SignedHeaders"] || "host").split(";");
      const headers = {};
      for (const h of signedHeaders) headers[h] = h === "host" ? host : req.headers[h];
      // The presigner signs with this header and then hoists it into the query, keeping its casing;
      // the payload hash in the canonical request is read from it.
      headers["X-Amz-Content-Sha256"] = query["X-Amz-Content-Sha256"] || "UNSIGNED-PAYLOAD";
      const unsignedQuery = { ...query };
      delete unsignedQuery["X-Amz-Signature"];
      const signed = await signer.presign(
        { method: req.method, protocol: "http:", hostname: host.split(":")[0], path: rawPath, query: unsignedQuery, headers },
        { signingDate: date, expiresIn: expires }
      );
      return safeEqual(signed.query["X-Amz-Signature"], given);
    }

    const auth = req.headers.authorization || "";
    const m = /^AWS4-HMAC-SHA256 Credential=([^/]+)\/[^,]+, ?SignedHeaders=([^,]+), ?Signature=([0-9a-f]+)$/.exec(auth);
    if (!m || m[1] !== accessKeyId) return false;
    const date = parseAmzDate(req.headers["x-amz-date"]);
    if (!date || Math.abs(Date.now() - date.getTime()) > 15 * 60 * 1000) return false;
    const payloadHash = req.headers["x-amz-content-sha256"];
    if (!payloadHash || payloadHash.startsWith("STREAMING-")) return false;
    if (payloadHash !== "UNSIGNED-PAYLOAD") {
      const actual = crypto.createHash("sha256").update(body || Buffer.alloc(0)).digest("hex");
      if (actual !== payloadHash) return false;
    }
    const headers = {};
    for (const h of m[2].split(";")) headers[h] = h === "host" ? host : req.headers[h];
    const signed = await signer.sign(
      { method: req.method, protocol: "http:", hostname: host.split(":")[0], path: rawPath, query, headers },
      { signingDate: date }
    );
    const sig = /Signature=([0-9a-f]+)/.exec(signed.headers.authorization || "");
    return !!sig && safeEqual(sig[1], m[3]);
  }

  function safeEqual(a, b) {
    const x = Buffer.from(String(a || ""));
    const y = Buffer.from(String(b || ""));
    return x.length === y.length && crypto.timingSafeEqual(x, y);
  }

  function readBody(req) {
    return new Promise((resolve, reject) => {
      const chunks = [];
      req.on("data", (c) => chunks.push(c));
      req.on("end", () => resolve(Buffer.concat(chunks)));
      req.on("error", reject);
    });
  }

  async function listKeys(dir, prefix, out) {
    let entries;
    try { entries = await fsp.readdir(dir, { withFileTypes: true }); } catch { return; }
    for (const e of entries) {
      const rel = prefix ? `${prefix}/${e.name}` : e.name;
      if (e.isDirectory()) await listKeys(path.join(dir, e.name), rel, out);
      else out.push(rel);
    }
  }

  const xmlEscape = (s) => String(s).replace(/[<>&'"]/g, (c) => ({ "<": "&lt;", ">": "&gt;", "&": "&amp;", "'": "&apos;", '"': "&quot;" }[c]));

  // Express handler, mounted at /_s3.
  return async function localS3(req, res) {
    try {
      const rawPath = req.originalUrl.split("?")[0];
      const rel = req.path.replace(/^\/+/, "");
      const slash = rel.indexOf("/");
      const bucket = decodeURIComponent(slash < 0 ? rel : rel.slice(0, slash));
      const key = slash < 0 ? "" : decodeURIComponent(rel.slice(slash + 1));
      if (!bucket) return sendError(res, 400, "InvalidBucketName");

      const needsBody = req.method === "PUT" || req.method === "POST";
      const body = needsBody ? await readBody(req) : null;

      const publicRead = (req.method === "GET" || req.method === "HEAD") && key.startsWith(PUBLIC_READ_PREFIX)
        && !req.query["X-Amz-Signature"] && !req.headers.authorization;
      if (!publicRead && !(await verify(req, rawPath, body))) {
        return sendError(res, 403, "SignatureDoesNotMatch");
      }

      // Bucket-level calls.
      if (!key) {
        if (req.method === "GET" && req.query["list-type"] === "2") {
          const prefix = String(req.query.prefix || "");
          const all = [];
          await listKeys(path.join(objectsRoot, bucket), "", all);
          const keys = all.filter((k) => k.startsWith(prefix)).sort();
          const max = Math.min(Number(req.query["max-keys"] || 1000), 1000);
          const start = req.query["continuation-token"] ? keys.indexOf(String(req.query["continuation-token"])) : 0;
          const page = keys.slice(Math.max(start, 0), Math.max(start, 0) + max);
          const next = keys[Math.max(start, 0) + max];
          const contents = await Promise.all(page.map(async (k) => {
            const st = await fsp.stat(path.join(objectsRoot, bucket, k));
            return `<Contents><Key>${xmlEscape(k)}</Key><Size>${st.size}</Size><LastModified>${st.mtime.toISOString()}</LastModified></Contents>`;
          }));
          return res.type("application/xml").send(
            `<?xml version="1.0" encoding="UTF-8"?><ListBucketResult><Name>${xmlEscape(bucket)}</Name><Prefix>${xmlEscape(prefix)}</Prefix>` +
            `<KeyCount>${page.length}</KeyCount><MaxKeys>${max}</MaxKeys><IsTruncated>${next ? "true" : "false"}</IsTruncated>` +
            (next ? `<NextContinuationToken>${xmlEscape(next)}</NextContinuationToken>` : "") +
            `${contents.join("")}</ListBucketResult>`
          );
        }
        if (req.method === "POST" && "delete" in req.query) {
          const keys = [...body.toString("utf8").matchAll(/<Key>([\s\S]*?)<\/Key>/g)].map((m) => m[1]
            .replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&quot;/g, '"').replace(/&apos;/g, "'").replace(/&amp;/g, "&"));
          for (const k of keys) {
            const p = filePaths(bucket, k);
            if (p) { await fsp.rm(p.obj, { force: true }); await fsp.rm(p.meta, { force: true }); }
          }
          return res.type("application/xml").send(
            `<?xml version="1.0" encoding="UTF-8"?><DeleteResult>${keys.map((k) => `<Deleted><Key>${xmlEscape(k)}</Key></Deleted>`).join("")}</DeleteResult>`
          );
        }
        return sendError(res, 501, "NotImplemented");
      }

      const p = filePaths(bucket, key);
      if (!p) return sendError(res, 400, "InvalidKey");

      if (req.method === "PUT") {
        await fsp.mkdir(path.dirname(p.obj), { recursive: true });
        await fsp.mkdir(path.dirname(p.meta), { recursive: true });
        await fsp.writeFile(p.obj, body);
        const etag = crypto.createHash("md5").update(body).digest("hex");
        await fsp.writeFile(p.meta, JSON.stringify({ contentType: req.headers["content-type"] || "application/octet-stream", etag }));
        res.set("ETag", `"${etag}"`);
        return res.status(200).end();
      }

      if (req.method === "GET" || req.method === "HEAD") {
        // Open first and stat the handle, so a concurrent delete cannot fail the stream mid-response.
        let fh;
        try { fh = await fsp.open(p.obj, "r"); } catch { return sendError(res, 404, "NoSuchKey"); }
        const st = await fh.stat();
        let meta = {};
        try { meta = JSON.parse(await fsp.readFile(p.meta, "utf8")); } catch { /* no sidecar */ }
        res.set("Content-Type", String(req.query["response-content-type"] || meta.contentType || "application/octet-stream"));
        if (req.query["response-content-disposition"]) res.set("Content-Disposition", String(req.query["response-content-disposition"]));
        res.set("Content-Length", String(st.size));
        res.set("Last-Modified", st.mtime.toUTCString());
        res.set("X-Content-Type-Options", "nosniff");
        if (meta.etag) res.set("ETag", `"${meta.etag}"`);
        if (req.method === "HEAD") { await fh.close(); return res.status(200).end(); }
        return fh.createReadStream().on("error", () => res.destroy()).pipe(res);
      }

      if (req.method === "DELETE") {
        await fsp.rm(p.obj, { force: true });
        await fsp.rm(p.meta, { force: true });
        return res.status(204).end();
      }

      return sendError(res, 405, "MethodNotAllowed");
    } catch (err) {
      console.error("[local-s3]", err);
      return sendError(res, 500, "InternalError", err.message);
    }
  };
}

module.exports = { createLocalS3 };
