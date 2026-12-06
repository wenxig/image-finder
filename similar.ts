import {
  mkdir,
  mkdtemp,
  link,
  lstat,
  readdir,
  rename,
  rm,
  unlink,
} from "node:fs/promises";
import { basename, dirname, extname, join, resolve } from "node:path";
import { tmpdir } from "node:os";
import { openSearchCache, type SearchEvidence } from "./similar-cache";

export const DEFAULT_THRESHOLD = 96;
export const SIZE_TOLERANCE = 0.05;
export const DEFAULT_SERVICE_URL = "https://yande.re";

type Fetcher = (...args: Parameters<typeof fetch>) => Promise<Response>;

export type ImageInfo = {
  path: string;
  width: number | null;
  height: number | null;
  bytes: number | null;
  extensions?: string[];
};

export type TagSet = {
  authors: string[];
  origins: string[];
  characters: string[];
};

export type SimilarResult = {
  postId: string;
  postUrl: string;
  imageUrl: string;
  width: number | null;
  height: number | null;
};

export type OriginalImage = {
  md5?: string;
  url: string | null;
  width: number | null;
  height: number | null;
  bytes: number | null;
};

export type SimilarMatch = SimilarResult & {
  similarity: number;
  tags: TagSet;
  original: OriginalImage;
  remoteLarger: boolean;
};

export type SearchItem = {
  sourcePath: string;
  path: string;
  sha256?: string;
  updatedAt?: string;
  local: ImageInfo;
  status: "matched" | "no-match" | "error";
  similarity: number | null;
  postUrl: string | null;
  tags: TagSet;
  original: OriginalImage | null;
  remoteLarger: boolean;
  updateAvailable: boolean;
  renamed: boolean;
  matches: SimilarMatch[];
  candidates: Array<{
    postId: string;
    postUrl: string;
    imageUrl: string;
    similarity: number | null;
    error?: string;
  }>;
  error?: string;
};

export type SearchReport = {
  version: 1;
  service: string;
  threshold: number;
  generatedAt: string;
  htmlPath?: string;
  items: SearchItem[];
};

type SearchOptions = {
  jobs?: number;
  refresh?: boolean;
  cacheDir?: string;
  threshold?: number;
  baseUrl?: string;
  rename?: boolean;
  fetcher?: Fetcher;
  cargoCwd?: string;
  reportPaths?: [string, string];
};

type UpdateOptions = {
  all?: boolean;
  htmlPath?: string;
  fetcher?: Fetcher;
};

const emptyTags = (): TagSet => ({ authors: [], origins: [], characters: [] });
const emptyOriginal = (): OriginalImage => ({
  url: null,
  width: null,
  height: null,
  bytes: null,
});

function httpUrl(value: unknown, base?: string): string | null {
  if (typeof value !== "string" || !value.trim()) return null;
  try {
    const url = new URL(value, base);
    return ["https:", "http:"].includes(url.protocol) ? url.href : null;
  } catch {
    return null;
  }
}

function positive(value: unknown): number | null {
  if (typeof value !== "number" && typeof value !== "string") return null;
  const number = Number(value);
  return Number.isSafeInteger(number) && number > 0 ? number : null;
}

function originalFileUrl(value: unknown, pageUrl: string): string | null {
  const url = httpUrl(value, pageUrl);
  return url && !/\/(?:sample|preview)\//i.test(new URL(url).pathname) ? url : null;
}

type RegisteredPost = {
  id: number;
  file_url?: string;
  sample_url?: string;
  preview_url?: string;
  jpeg_url?: string;
  jpeg_width?: number;
  jpeg_height?: number;
  jpeg_file_size?: number;
  width?: number;
  height?: number;
  file_size?: number;
  md5?: string;
};

function registeredPosts(html: string): Map<string, RegisteredPost> {
  const posts = new Map<string, RegisteredPost>();
  // The site serializes the arguments as JSON. Never evaluate the page's scripts.
  const calls = /\bPost\.(register_resp|register)\((\{[^\r\n]*?\})\);?(?=[ \t]*(?:\r?\n|<\/script>|$))/g;
  for (const [, method, argument] of html.matchAll(calls)) {
    try {
      const payload = JSON.parse(argument!);
      const entries = method === "register_resp" ? payload.posts : [payload];
      if (!Array.isArray(entries)) continue;
      for (const post of entries) {
        if (positive(post?.id)) posts.set(String(post.id), post);
      }
    } catch {
      continue;
    }
  }
  return posts;
}

function postIdFromUrl(value: string): string | undefined {
  return /^(?:\/post\/(?:show\/)?|\/posts?\/)(\d+)\/?$/.exec(new URL(value).pathname)?.[1];
}

export function parseSimilarPage(html: string, pageUrl: string): SimilarResult[] {
  const posts = registeredPosts(html);
  const results = new Map<string, SimilarResult>();
  let current: SimilarResult | undefined;
  new HTMLRewriter()
    .on("a[href]", {
      element(anchor) {
        const postUrl = httpUrl(anchor.getAttribute("href"), pageUrl);
        if (!postUrl || new URL(postUrl).origin !== new URL(pageUrl).origin) return;
        const postId = postIdFromUrl(postUrl);
        if (!postId || results.has(postId)) return;
        current = { postId, postUrl, imageUrl: "", width: null, height: null };
        const result = current;
        anchor.onEndTag(() => {
          if (result.imageUrl) results.set(postId, result);
          current = undefined;
        });
      },
    })
    .on("a[href] img", {
      element(image) {
        if (!current) return;
        const post = posts.get(current.postId);
        const url = httpUrl(post?.sample_url, pageUrl) ??
          httpUrl(post?.file_url, pageUrl) ??
          httpUrl(image.getAttribute("data-src") ?? image.getAttribute("src"), pageUrl) ??
          httpUrl(post?.preview_url, pageUrl);
        if (!url) return;
        current.imageUrl = url;
        current.width = positive(post?.width) ?? positive(image.getAttribute("width"));
        current.height = positive(post?.height) ?? positive(image.getAttribute("height"));
      },
    })
    .transform(html);
  return [...results.values()];
}

const TAG_CATEGORIES = {
  artist: "authors",
  copyright: "origins",
  character: "characters",
} as const;

export function parsePostPage(
  html: string,
  pageUrl: string,
): { tags: TagSet; original: OriginalImage } {
  const tags = emptyTags();
  const post = registeredPosts(html).get(postIdFromUrl(pageUrl) ?? "");
  const original = emptyOriginal();
  let originalPng: string | null = null;
  let originalView: string | null = null;
  let originalDownload: string | null = null;
  let sidebarFound = false;
  let dimensions = "";
  const rewriter = new HTMLRewriter()
    .on("#tag-sidebar", { element() { sidebarFound = true; } })
    .on("#stats li", { text(text) { dimensions += text.text; } })
    .on(".sidebar a#png", {
      element(anchor) { originalPng = originalFileUrl(anchor.getAttribute("href"), pageUrl); },
    })
    .on(".sidebar a#highres-show", {
      element(anchor) { originalView = originalFileUrl(anchor.getAttribute("href"), pageUrl); },
    })
    .on(".sidebar a#highres", {
      element(anchor) { originalDownload = originalFileUrl(anchor.getAttribute("href"), pageUrl); },
    });
  for (const [type, category] of Object.entries(TAG_CATEGORIES)) {
    const selector = `li.tag-type-${type} a[href*="tags="]`;
    rewriter.on(selector, {
      element(anchor) {
        const url = httpUrl(anchor.getAttribute("href"), pageUrl);
        const name = url && new URL(url).searchParams.get("tags")
          ?.replace(/^(?:artist|copyright|character):/i, "").replaceAll("_", " ").trim();
        if (name && !tags[category].includes(name)) tags[category].push(name);
      },
    });
  }
  rewriter.transform(html);
  const registeredOriginal = originalFileUrl(post?.file_url, pageUrl);
  original.url = originalPng ?? originalView ?? originalDownload ?? registeredOriginal;
  if (!sidebarFound && !post && !original.url && !Object.values(tags).some((group) => group.length))
    throw new Error("图片页面缺少 Yande.re 的标签和原图信息");
  const size = /\bSize:\s*(\d+)\s*[x×]\s*(\d+)/i.exec(dimensions);
  if (original.url && original.url === registeredOriginal) {
    original.width = positive(post?.width) ?? positive(size?.[1]);
    original.height = positive(post?.height) ?? positive(size?.[2]);
    original.bytes = positive(post?.file_size);
    if (post?.md5 && /^[\da-f]{32}$/i.test(post.md5)) original.md5 = post.md5;
  } else if (original.url && original.url === httpUrl(post?.jpeg_url, pageUrl)) {
    original.width = positive(post?.jpeg_width);
    original.height = positive(post?.jpeg_height);
    original.bytes = positive(post?.jpeg_file_size);
  } else if (original.url) {
    original.width = positive(size?.[1]);
    original.height = positive(size?.[2]);
  }
  return { tags, original };
}

export function isRemoteLarger(
  local: Pick<ImageInfo, "width" | "height" | "bytes">,
  remote: Pick<OriginalImage, "width" | "height" | "bytes">,
  tolerance = SIZE_TOLERANCE,
): boolean {
  const largerFile = local.bytes !== null && remote.bytes !== null &&
    (remote.bytes - local.bytes) / local.bytes > tolerance;
  if (
    local.width !== null &&
    local.height !== null &&
    remote.width !== null &&
    remote.height !== null
  ) {
    const widthDifference = (remote.width - local.width) / local.width;
    const heightDifference = (remote.height - local.height) / local.height;
    return widthDifference > tolerance || heightDifference > tolerance ||
      (widthDifference >= -tolerance && heightDifference >= -tolerance && largerFile);
  }
  return largerFile;
}

function safeFilenamePart(value: string): string {
  return value
    .normalize("NFC")
    .replace(/[\\/:*?"<>|\u0000-\u001f]/g, "_")
    .replace(/\s+/g, " ")
    .trim();
}

export function buildFilename(
  originalPath: string,
  tags: TagSet,
  digest: string,
): string {
  const authors = tags.authors.map(safeFilenamePart).filter(Boolean).join(",");
  const origins = tags.origins.map(safeFilenamePart).filter(Boolean).join(",");
  const characters = tags.characters.map(safeFilenamePart).filter(Boolean).join(",");
  const extension = extname(originalPath);
  const suffix = `-${digest.slice(0, 8)}${extension}`;
  const prefix = `[${authors}](${origins})${characters}`;
  let name = "";
  let remaining = 230 - Buffer.byteLength(suffix);
  for (const character of prefix) {
    remaining -= Buffer.byteLength(character);
    if (remaining < 0) break;
    name += character;
  }
  return name + suffix;
}

async function moveWithoutOverwrite(
  source: string,
  target: string,
): Promise<string> {
  const extension = extname(target);
  const stem = target.slice(0, target.length - extension.length);
  for (let index = 1; ; index++) {
    const candidate = index === 1 ? target : `${stem}-${index}${extension}`;
    if (candidate === source) return source;
    try {
      await link(source, candidate);
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code === "EEXIST") continue;
      throw error;
    }
    try {
      await unlink(source);
    } catch (error) {
      await unlink(candidate);
      throw error;
    }
    return candidate;
  }
}

async function buildRust(cwd: string): Promise<string> {
  const build = Bun.spawn(["cargo", "build", "--release", "--locked", "--bin", "image-finder", "--message-format=json-render-diagnostics"], {
    cwd, stdout: "pipe", stderr: "pipe",
  });
  const [stdout, stderr, code] = await Promise.all([
    new Response(build.stdout).text(), new Response(build.stderr).text(), build.exited,
  ]);
  if (code !== 0) throw new Error(stderr.trim() || `Cargo 退出码 ${code}`);
  for (const line of stdout.trim().split("\n")) {
    const artifact = JSON.parse(line);
    if (artifact.target?.name === "image-finder" && typeof artifact.executable === "string")
      return artifact.executable;
  }
  throw new Error("Cargo 未返回 image-finder 的可执行文件");
}

const rustBuilds = new Map<string, Promise<string>>();

async function spawnRust(command: string, paths: string[], cargoCwd: string) {
  let executable = rustBuilds.get(cargoCwd);
  if (!executable) {
    executable = buildRust(cargoCwd).catch((error) => {
      rustBuilds.delete(cargoCwd);
      throw error;
    });
    rustBuilds.set(cargoCwd, executable);
  }
  return Bun.spawn([await executable, command, ...paths], { cwd: cargoCwd, stdout: "pipe", stderr: "pipe" });
}

async function runRust(
  command: "score" | "info",
  paths: string[],
  cargoCwd: string,
): Promise<Array<Record<string, unknown>>> {
  if (!paths.length) return [];
  const process = await spawnRust(command, paths, cargoCwd);
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(process.stdout).text(),
    new Response(process.stderr).text(),
    process.exited,
  ]);
  const rows: Array<Record<string, unknown>> = [];
  for (const line of stdout.split(/\r?\n/)) {
    if (!line.trim()) continue;
    try {
      rows.push(JSON.parse(line) as Record<string, unknown>);
    } catch {
      throw new Error(`Rust ${command} 输出无法解析：${line}`);
    }
  }
  if (exitCode !== 0 && exitCode !== 2)
    throw new Error(stderr.trim() || `Rust ${command} 退出码 ${exitCode}`);
  return rows;
}

async function localInfo(
  paths: string[],
  cargoCwd: string,
): Promise<Map<string, ImageInfo>> {
  const rows = await runRust("info", paths, cargoCwd);
  return new Map(
    rows.flatMap((row) => {
      if (
        typeof row.path !== "string" ||
        typeof row.width !== "number" ||
        typeof row.height !== "number" ||
        typeof row.bytes !== "number"
      )
        return [];
      return [
        [row.path, { path: row.path, width: row.width, height: row.height, bytes: row.bytes, extensions: row.extensions as string[] }],
      ] as const;
    }),
  );
}

async function scores(
  sourcePath: string,
  candidatePaths: string[],
  cargoCwd: string,
): Promise<Map<string, number>> {
  if (!candidatePaths.length) return new Map();
  const rows = await runRust("score", [sourcePath, ...candidatePaths], cargoCwd);
  return new Map(
    rows.flatMap((row) =>
      typeof row.path === "string" && typeof row.similarity === "number"
        ? ([[row.path, row.similarity]] as const)
        : [],
    ),
  );
}

async function searchThumbnail(path: string, cargoCwd: string): Promise<ArrayBuffer> {
  const process = await spawnRust("search-thumbnail", [path], cargoCwd);
  const [png, stderr, exitCode] = await Promise.all([
    new Response(process.stdout).arrayBuffer(),
    new Response(process.stderr).text(),
    process.exited,
  ]);
  if (exitCode !== 0) throw new Error(stderr.trim() || "无法生成搜图缩略图");
  return png;
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

const networkFetch: Fetcher = (input, init) =>
  fetch(input, { ...init, signal: AbortSignal.timeout(60_000) });

async function responseError(response: Response, action: string): Promise<Error> {
  const detail = (await response.text()).slice(0, 500).replace(/\s+/g, " ");
  return new Error(`${action}失败（HTTP ${response.status}）${detail ? `：${detail}` : ""}`);
}

async function searchResponse(response: Response) {
  if (!response.ok) throw await responseError(response, "上传搜图请求");
  let payload: unknown;
  try {
    payload = await response.json();
  } catch {
    throw new Error("上传搜图请求返回的 JSON 无法解析");
  }
  const record = payload as Record<string, unknown>;
  if (!record || typeof record !== "object") throw new Error("上传响应缺少 search_id");
  const nested = record.response as Record<string, unknown> | undefined;
  const searchId = record.search_id ?? nested?.search_id;
  if (record.success === false || nested?.success === false)
    throw new Error(`上传搜图请求失败：${String(nested?.reason ?? record.reason ?? "未知错误")}`);
  if (typeof searchId !== "string" && typeof searchId !== "number")
    throw new Error("上传响应缺少 search_id");
  return { searchId: String(searchId), data: nested ?? record };
}

async function findCandidates(png: ArrayBuffer, serviceUrl: string, fetcher: Fetcher): Promise<SimilarResult[]> {
  const url = new URL("/post/similar.json", serviceUrl);
  url.searchParams.set("services", url.hostname);
  const headers = { accept: "application/json", "user-agent": "image-finder/0.1" };
  let result = await searchResponse(await fetcher(url, {
    method: "POST",
    headers: { ...headers, "content-type": "application/json" },
    body: JSON.stringify({ url: `data:image/png;base64,${Buffer.from(png).toString("base64")}` }),
  }));
  const errors = result.data.error;
  if (Array.isArray(errors) && errors.length && errors.every((err) => err?.message === "Timed out")) {
    url.searchParams.set("search_id", result.searchId);
    result = await searchResponse(await fetcher(url, { headers }));
  }
  const { searchId, data: payloadData } = result;
  if (payloadData.error && (!Array.isArray(payloadData.error) || payloadData.error.length))
    throw new Error(`搜图服务返回错误：${JSON.stringify(payloadData.error)}`);
  if (Array.isArray(payloadData.posts)) {
    const candidates = new Map<string, SimilarResult>();
    for (const post of payloadData.posts) {
      const id = positive(post?.id);
      const imageUrl = httpUrl(post?.sample_url, serviceUrl) ?? httpUrl(post?.file_url, serviceUrl)
        ?? httpUrl(post?.preview_url, serviceUrl);
      if (!id || !imageUrl || post.service) break;
      const postId = String(id);
      candidates.set(postId, {
        postId, postUrl: new URL(`/post/show/${id}`, serviceUrl).href, imageUrl,
        width: positive(post.width), height: positive(post.height),
      });
    }
    if (candidates.size === payloadData.posts.length) return [...candidates.values()];
  }
  const similarUrl = new URL("/post/similar", serviceUrl);
  similarUrl.searchParams.set("search_id", String(searchId));
  similarUrl.searchParams.set("services", similarUrl.hostname);
  const pageResponse = await fetcher(similarUrl, {
    headers: { accept: "text/html", "user-agent": "image-finder/0.1" },
  });
  if (!pageResponse.ok) throw await responseError(pageResponse, "读取搜图结果");
  const html = await pageResponse.text();
  const candidates = parseSimilarPage(html, similarUrl.href);
  if (!candidates.length && (!html.includes("action-post-similar") || registeredPosts(html).size))
    throw new Error("无法识别搜图结果页面");
  return candidates;
}

async function downloadCandidate(
  candidate: SimilarResult,
  directory: string,
  index: number,
  fetcher: Fetcher,
): Promise<string> {
  const response = await fetcher(candidate.imageUrl, {
    headers: { accept: "image/*", "user-agent": "image-finder/0.1" },
  });
  if (!response.ok) throw await responseError(response, "下载相似图");
  const path = join(directory, String(index));
  await Bun.write(path, response);
  return path;
}

async function mapLimit<T, U>(
  values: T[],
  limit: number,
  callback: (value: T, index: number) => Promise<U>,
): Promise<U[]> {
  const results = new Array<U>(values.length);
  let next = 0;
  async function worker() {
    while (true) {
      const index = next++;
      if (index >= values.length) return;
      results[index] = await callback(values[index]!, index);
    }
  }
  await Promise.all(Array.from({ length: Math.min(limit, values.length) }, worker));
  return results;
}

// Return a slot in finally so a failed request or decode cannot stall other images.
function limitConcurrency(max: number) {
  let available = max;
  const waiting: Array<() => void> = [];
  return async function run<T>(task: () => Promise<T>): Promise<T> {
    if (available > 0) available--;
    else await new Promise<void>((resolve) => waiting.push(resolve));
    try {
      return await task();
    } finally {
      const next = waiting.shift();
      if (next) next();
      else available++;
    }
  };
}

async function searchOne(
  sourcePath: string,
  local: ImageInfo,
  options: {
    baseUrl: string; threshold: number; cargoCwd: string; fetcher: Fetcher;
    decode: ReturnType<typeof limitConcurrency>;
    request: ReturnType<typeof limitConcurrency>;
  },
): Promise<SearchEvidence> {
  const png = await options.decode(() => searchThumbnail(sourcePath, options.cargoCwd));
  const candidates = await options.request(() => findCandidates(png, options.baseUrl, options.fetcher));
  if (!candidates.length) return { candidates: [], matches: [] };
  const temporary = await mkdtemp(join(tmpdir(), "image-finder-similar-"));
  const candidateRows: SearchItem["candidates"] = [];
  try {
    const downloads = await mapLimit(candidates, 4, async (candidate, index) => {
      const row: SearchItem["candidates"][number] = {
        postId: candidate.postId,
        postUrl: candidate.postUrl,
        imageUrl: candidate.imageUrl,
        similarity: null,
      };
      try {
        const path = await options.request(() => downloadCandidate(candidate, temporary, index, options.fetcher));
        return { candidate, row, path };
      } catch (error) {
        row.error = errorMessage(error);
        return { candidate, row, path: null };
      }
    });
    candidateRows.push(...downloads.map(({ row }) => row));
    const scoreMap = await options.decode(() => scores(
      sourcePath,
      downloads.flatMap(({ path }) => path ? [path] : []),
      options.cargoCwd,
    ));
    const passing = downloads.flatMap(({ candidate, row, path }) => {
      if (!path) return [];
      const similarity = scoreMap.get(path);
      if (similarity === undefined) {
        row.error = "无法解码候选图片";
        return [];
      }
      row.similarity = similarity;
      return similarity > options.threshold ? [{ candidate, row, similarity }] : [];
    }).sort((a, b) => b.similarity - a.similarity);

    const details = await mapLimit(passing, 4, async ({ candidate, row, similarity }) => {
      try {
        const detail = await options.request(async () => {
          const response = await options.fetcher(candidate.postUrl, {
            headers: { accept: "text/html", "user-agent": "image-finder/0.1" },
          });
          if (!response.ok) throw await responseError(response, "读取图片页面");
          return parsePostPage(await response.text(), candidate.postUrl);
        });
        return { ...candidate, similarity, ...detail, remoteLarger: isRemoteLarger(local, detail.original) };
      } catch (error) {
        row.error = errorMessage(error);
        return null;
      }
    });
    return { matches: details.filter((match) => match !== null), candidates: candidateRows };
  } finally {
    await rm(temporary, { recursive: true, force: true });
  }
}

async function imagePaths(input: string): Promise<string[]> {
  const absolute = resolve(input);
  const info = await lstat(absolute);
  if (info.isFile()) return [absolute];
  if (!info.isDirectory()) throw new Error(`${input} 不是文件或目录`);
  const entries = await readdir(absolute, { withFileTypes: true });
  return entries
    .filter((entry) => entry.isFile() && /\.(?:jpe?g|png|webp|gif|bmp|tiff?|pnm|ppm|pgm|pbm)$/i.test(entry.name))
    .map((entry) => join(absolute, entry.name))
    .sort((a, b) => a.localeCompare(b));
}

async function fileStamp(path: string): Promise<string> {
  const stat = await lstat(path, { bigint: true });
  if (!stat.isFile()) throw new Error("本地路径不是普通文件");
  return [stat.dev, stat.ino, stat.size, stat.mtimeNs, stat.ctimeNs].join("/");
}

async function checkFileStamp(path: string, stamp: string) {
  if (await fileStamp(path) !== stamp) throw new Error("本地图片在搜图期间已变更，请重新搜图");
}

export async function searchImages(
  input: string,
  options: SearchOptions = {},
): Promise<SearchReport> {
  const threshold = options.threshold ?? DEFAULT_THRESHOLD;
  if (!Number.isFinite(threshold) || threshold < 0 || threshold > 100)
    throw new Error("--threshold 应为 0 到 100 的数字");
  const jobs = options.jobs ?? 8;
  if (!Number.isInteger(jobs) || jobs < 1 || jobs > 32) throw new Error("--jobs 应为 1 到 32 的整数");
  const paths = await imagePaths(input);
  const cargoCwd = options.cargoCwd ?? import.meta.dir;
  if (options.reportPaths) await checkReportPaths(options.reportPaths, paths);
  const fetcher = options.fetcher ?? networkFetch;
  const service = options.baseUrl ?? DEFAULT_SERVICE_URL;
  const decode = limitConcurrency(2);
  const request = limitConcurrency(Math.min(16, jobs * 4));
  const pending = new Map<string, Promise<SearchEvidence>>();
  const cache = !options.fetcher || options.cacheDir
    ? await openSearchCache(options.cacheDir).catch((error) => {
        console.error(`搜图缓存不可用：${errorMessage(error)}`);
        return undefined;
      })
    : undefined;

  async function searchFresh(sourcePath: string, local: ImageInfo, key: string, stamp: string) {
    const active = pending.get(key);
    if (active) return active;
    const search = searchOne(sourcePath, local, {
      threshold, baseUrl: service, cargoCwd, fetcher, decode, request,
    }).then(async (evidence) => {
      await checkFileStamp(sourcePath, stamp);
      if (!evidence.candidates.some((row) => row.error)) {
        const { path, ...dimensions } = local;
        cache?.write(key, { ...evidence, local: dimensions });
      }
      return evidence;
    });
    pending.set(key, search);
    try {
      return await search;
    } finally {
      pending.delete(key);
    }
  }

  let items: SearchItem[];
  try {
    items = await mapLimit(paths, jobs, async (sourcePath): Promise<SearchItem> => {
      const local = { path: sourcePath, width: null, height: null, bytes: null };
      const item: SearchItem = {
        sourcePath, path: sourcePath, local, status: "error", similarity: null, postUrl: null,
        tags: emptyTags(), original: null, remoteLarger: false, updateAvailable: false,
        renamed: false, matches: [], candidates: [],
      };
      try {
        const stamp = await fileStamp(sourcePath);
        item.local.bytes = Bun.file(sourcePath).size;
        const digest = await fileDigest(sourcePath, "sha256");
        const key = JSON.stringify([service, threshold, digest]);
        const hit = options.refresh ? undefined : cache?.read(key);
        const info = hit?.local ?? (await decode(() => localInfo([sourcePath], cargoCwd))).get(sourcePath);
        if (!info) throw new Error("无法读取本地图片");
        item.local = { ...info, path: sourcePath };
        const evidence = hit ?? await searchFresh(sourcePath, item.local, key, stamp);
        await checkFileStamp(sourcePath, stamp);
        item.matches = evidence.matches;
        item.candidates = evidence.candidates;
        const selected = item.matches[0];
        if (selected) {
          item.status = "matched";
          item.similarity = selected.similarity;
          item.postUrl = selected.postUrl;
          item.tags = selected.tags;
          item.original = selected.original;
          item.remoteLarger = selected.remoteLarger;
          item.updateAvailable = Boolean(selected.remoteLarger && selected.original.url);
          item.sha256 = digest;
        } else if (!item.candidates.some((row) => row.error)) {
          item.status = "no-match";
        }
      } catch (error) {
        item.error = errorMessage(error);
      }
      return item;
    });
  } finally {
    cache?.close();
  }

  // Commit renames in input order, including when identical images share a target name.
  if (options.rename ?? true) {
    for (const item of items) {
      if (!item.sha256 || item.status !== "matched") continue;
      try {
        if (await fileDigest(item.path, "sha256") !== item.sha256)
          throw new Error("本地图片在搜图期间已变更，请重新搜图");
        const name = buildFilename(item.path, item.tags, item.sha256);
        item.path = await moveWithoutOverwrite(item.path, join(dirname(item.path), name));
        item.renamed = item.path !== item.sourcePath;
        item.local.path = item.path;
      } catch (error) {
        item.status = "error";
        item.error = errorMessage(error);
      }
    }
  }
  return {
    version: 1,
    service,
    threshold,
    generatedAt: new Date().toISOString(),
    items,
  };
}

function esc(value: unknown): string {
  return Bun.escapeHTML(String(value ?? ""));
}

export function renderReportHtml(report: SearchReport): string {
  const rows = report.items
    .map((item) => {
      const original = item.original;
      const sizeLabel = ({ width, height, bytes }: ImageInfo | OriginalImage) =>
        `${width ?? "?"} × ${height ?? "?"}${bytes == null ? "" : ` · ${(bytes / 1_000_000).toFixed(2)} MB`}`;
      const localSize = sizeLabel(item.local);
      const remoteSize = original ? sizeLabel(original) : "—";
      const originalUrl = httpUrl(original?.url);
      const originalLink = originalUrl
        ? `<br><a href="${esc(originalUrl)}" rel="noopener">查看原图</a>`
        : "";
      const errors = [item.error, ...item.candidates?.map((candidate) => candidate.error) ?? []]
        .filter(Boolean);
      const status = item.updatedAt
        ? "已更新高清图"
        : item.updateAvailable
          ? "可更新高清图"
          : item.remoteLarger
            ? "原图尺寸较大"
            : item.status === "matched"
              ? "已匹配"
              : item.status === "error"
                ? "搜图失败"
                : "没有超过阈值的结果";
      const statusText = [status, ...errors].join(" · ");
      const postUrl = httpUrl(item.postUrl);
      const match = postUrl
        ? `<a href="${esc(postUrl)}" rel="noopener">${esc(postUrl)}</a>`
        : "—";
      return `<tr><td><code>${esc(item.path)}</code></td><td>${esc(item.similarity === null ? "—" : `${item.similarity.toFixed(2)}%`)}</td><td>${esc(item.tags.authors.join(", "))}</td><td>${esc(item.tags.origins.join(", "))}</td><td>${esc(item.tags.characters.join(", "))}</td><td>${esc(localSize)}</td><td>${esc(remoteSize)}${originalLink}</td><td class="${item.updateAvailable ? "larger" : ""}">${esc(statusText)}</td><td>${match}</td></tr>`;
    })
    .join("");
  return `<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>搜图报告</title><style>body{margin:2rem;color:#20242a;background:#f5f6f8;font:14px system-ui,sans-serif}main{overflow:auto;background:#fff;border:1px solid #d9dde3;border-radius:8px}table{border-collapse:collapse;width:100%;min-width:1100px}th,td{padding:.65rem .8rem;border-bottom:1px solid #e5e7eb;text-align:left;vertical-align:top}th{background:#eef1f5;white-space:nowrap}code{overflow-wrap:anywhere}.larger{color:#a33b00;font-weight:700}a{color:#1769aa}</style></head><body><h1>搜图报告</h1><p>阈值 ${esc(report.threshold)}，生成于 ${esc(report.generatedAt)}</p><main><table><thead><tr><th>本地文件</th><th>相似度</th><th>作者</th><th>原作</th><th>角色</th><th>本地尺寸</th><th>网站原图尺寸</th><th>状态</th><th>图片页面</th></tr></thead><tbody>${rows || "<tr><td colspan=9>没有图片</td></tr>"}</tbody></table></main></body></html>`;
}

async function checkReportPaths(paths: [string, string], images: string[]): Promise<void> {
  const [jsonPath, htmlPath] = paths.map((path) => resolve(path)) as [string, string];
  const imageSet = new Set(images.map((path) => resolve(path)));
  if (jsonPath === htmlPath || imageSet.has(jsonPath) || imageSet.has(htmlPath))
    throw new Error("JSON、HTML 与图片必须使用不同的路径");
  for (const path of [jsonPath, htmlPath]) {
    const existing = await lstat(path).catch((error: NodeJS.ErrnoException) => {
      if (error.code !== "ENOENT") throw error;
    });
    if (existing?.isDirectory()) throw new Error("报告路径不能是目录");
    await mkdir(dirname(path), { recursive: true });
  }
}

async function writeReportFile(path: string, content: string): Promise<void> {
  const absolute = resolve(path);
  await mkdir(dirname(absolute), { recursive: true });
  const temporary = `${absolute}.image-finder-${crypto.randomUUID()}.tmp`;
  try {
    await Bun.write(temporary, content);
    await rename(temporary, absolute);
  } finally {
    await rm(temporary, { force: true });
  }
}

export async function writeReports(
  report: SearchReport,
  jsonPath: string,
  htmlPath: string,
): Promise<void> {
  await checkReportPaths([jsonPath, htmlPath], report.items.map((item) => item.path));
  report.htmlPath = resolve(htmlPath);
  await writeReportFile(jsonPath, `${JSON.stringify(report, null, 2)}
`);
  await writeReportFile(htmlPath, renderReportHtml(report));
}

async function fileDigest(path: string, algorithm: "sha256" | "md5"): Promise<string> {
  const hasher = new Bun.CryptoHasher(algorithm);
  for await (const chunk of Bun.file(path).stream()) hasher.update(chunk);
  return hasher.digest("hex");
}

async function updateImage(
  item: SearchItem,
  fetcher: Fetcher,
  all: boolean,
  threshold: number,
): Promise<void> {
  const path = resolve(item.path || item.sourcePath);
  const postUrl = httpUrl(item.postUrl);
  if (!postUrl) throw new Error("报告缺少图片详情页地址");

  const source = await lstat(path);
  if (!source.isFile()) throw new Error("本地路径不是普通文件");
  const local = (await localInfo([path], import.meta.dir)).get(path);
  if (!local) throw new Error("无法读取本地图片");
  const currentDigest = await fileDigest(path, "sha256");
  if (item.sha256 && currentDigest !== item.sha256)
    throw new Error("本地图片内容已变更，请重新搜图");

  const detail = await fetcher(postUrl, {
    headers: { accept: "text/html", "user-agent": "image-finder/0.1" },
  });
  if (!detail.ok) throw await responseError(detail, "读取图片页面");
  const { original } = parsePostPage(await detail.text(), postUrl);
  if (!original.url) throw new Error("详情页没有可下载的原图地址");

  const directory = await mkdtemp(join(dirname(path), ".image-finder-update-"));
  const temporary = join(directory, "original");
  try {
    const response = await fetcher(original.url, {
      headers: { accept: "image/*", "user-agent": "image-finder/0.1" },
    });
    if (!response.ok) throw await responseError(response, "下载高清图");
    await Bun.write(temporary, response);
    const remote = (await localInfo([temporary], import.meta.dir)).get(temporary);
    const extension = remote?.extensions?.[0];
    if (!remote || !extension) throw new Error("下载内容不是可识别的图片");
    const md5 = original.md5;
    if (md5) {
      if (await fileDigest(temporary, "md5") !== md5.toLowerCase())
        throw new Error("下载文件与网站原图校验和不符");
    } else {
      const score = (await scores(path, [temporary], import.meta.dir)).get(temporary);
      if (score === undefined || score <= threshold)
        throw new Error("下载图片无法解码或与本地图不匹配");
    }
    if (!all && !isRemoteLarger(local, remote))
      throw new Error("下载图片的实际尺寸未超过本地图片 5%");
    const digest = await fileDigest(temporary, "sha256");
    const current = await lstat(path);
    if (source.ino !== current.ino || source.dev !== current.dev || source.ctimeMs !== current.ctimeMs)
      throw new Error("本地图片在下载期间已变更，请重新搜图");

    const previousExtension = extname(path);
    let finalPath = path;
    if (remote.extensions?.includes(previousExtension.slice(1).toLowerCase())) {
      await rename(temporary, path);
    } else {
      const target = `${path.slice(0, path.length - previousExtension.length)}.${extension}`;
      finalPath = await moveWithoutOverwrite(temporary, target);
      try {
        await unlink(path);
      } catch (error) {
        await unlink(finalPath);
        throw error;
      }
    }
    item.path = finalPath;
    item.original = original;
    item.local = { ...remote, path: finalPath };
    item.sha256 = digest;
    item.remoteLarger = false;
    item.updateAvailable = false;
    item.updatedAt = new Date().toISOString();
    delete item.error;
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
}

export async function updateReport(
  reportPath: string,
  options: UpdateOptions = {},
): Promise<{ updated: number; failed: number }> {
  const parsed: SearchReport | SearchItem[] = await Bun.file(reportPath).json();
  const report: SearchReport = Array.isArray(parsed)
    ? {
        version: 1,
        service: DEFAULT_SERVICE_URL,
        threshold: DEFAULT_THRESHOLD,
        generatedAt: new Date().toISOString(),
        items: parsed,
      }
    : parsed;
  if (!Array.isArray(report?.items)) throw new Error("报告 JSON 缺少 items");
  const defaultHtmlPath = /\.json$/i.test(reportPath)
    ? reportPath.replace(/\.json$/i, ".html")
    : `${reportPath}.html`;
  const htmlPath = options.htmlPath ?? report.htmlPath ?? defaultHtmlPath;
  await checkReportPaths([reportPath, htmlPath], report.items.map((item) => item.path || item.sourcePath));
  const fetcher = options.fetcher ?? networkFetch;
  let updated = 0;
  let failed = 0;
  for (const item of report.items) {
    if (item.status !== "matched" || item.updatedAt) continue;
    if (!options.all && !item.updateAvailable && !item.remoteLarger) continue;
    try {
      await updateImage(item, fetcher, options.all ?? false, report.threshold ?? DEFAULT_THRESHOLD);
      updated++;
    } catch (error) {
      item.error = errorMessage(error);
      failed++;
    }
  }
  await writeReports(report, reportPath, htmlPath);
  return { updated, failed };
}
