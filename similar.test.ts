import { expect, test } from "bun:test";
import { Database } from "bun:sqlite";
import { mkdtemp, rm } from "node:fs/promises";
import { join } from "node:path";
import { tmpdir } from "node:os";
import {
  isRemoteLarger,
  parsePostPage,
  parseSimilarPage,
  searchImages,
  updateReport,
  writeReports,
  type SearchReport,
} from "./similar";

function ppm(size: number): Uint8Array<ArrayBuffer> {
  const pixels = Buffer.alloc(size * size * 3);
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      const offset = (y * size + x) * 3;
      pixels[offset] = x < size / 2 ? 220 : 20;
      pixels[offset + 1] = y < size / 2 ? 40 : 210;
      pixels[offset + 2] = (Math.floor(x * 32 / size) * 7 + Math.floor(y * 32 / size) * 11) % 256;
    }
  }
  return new Uint8Array(Buffer.concat([Buffer.from(`P6\n${size} ${size}\n255\n`), pixels]));
}

test("parses yande similar cards and categorized tags with original dimensions", () => {
  const page = parseSimilarPage(
    `<ul id="post-list-posts">
      <li id="psource"><a href="/data/search/upload.jpg"><img src="/data/search/upload.jpg"></a></li>
      <li id="p123"><a class="thumb" href="/post/show/123?x=1"><img src="/data/preview/123.jpg"></a></li>
    </ul><script>
      Post.register({"id":123,"sample_url":"/sample/123.jpg","width":640,"height":480})
    </script>`,
    "https://yande.re/post/similar?search_id=x",
  );
  expect(page).toEqual([
    {
      postId: "123",
      postUrl: "https://yande.re/post/show/123?x=1",
      imageUrl: "https://yande.re/sample/123.jpg",
      width: 640,
      height: 480,
    },
  ]);

  const post = parsePostPage(
    `<div class="sidebar"><ul><li class="tag-type-artist"><a href="/post?tags=artist%3Aexample">artist:example</a></li><li class="tag-type-copyright"><a href="/post?tags=copyright%3Aseries">copyright:series</a></li><li class="tag-type-character"><a href="/post?tags=character%3Ahero">character:hero</a></li></ul><div id="stats"><ul><li>Size: 640x480</li></ul></div><a id="highres-show" href="/original/123.png">View larger version</a></div><meta property="og:image:width" content="200"><meta property="og:image:height" content="150">`,
    "https://yande.re/post/show/123",
  );
  expect(post.tags).toEqual({
    authors: ["example"],
    origins: ["series"],
    characters: ["hero"],
  });
  expect(post.original).toEqual({
    url: "https://yande.re/original/123.png",
    width: 640,
    height: 480,
    bytes: null,
  });
});

test("chooses the sidebar's lossless original and falls back to registered full-size metadata", () => {
  const pageUrl = "https://yande.re/post/show/123";
  const metadata = '<script>Post.register_resp({"posts":[{"id":123,"file_url":"/image/full.png","width":2000,"height":3000,"file_size":4500000,"md5":"12345678901234567890123456789012","jpeg_url":"/jpeg/full.jpg","jpeg_width":2000,"jpeg_height":3000,"jpeg_file_size":500000}]});</script>';
  const pngPage = '<div class="sidebar"><a id="highres-show" href="/jpeg/full.jpg">View larger version</a><a id="png" href="/image/full.png">Download PNG</a></div><img id="image" src="/sample/display.jpg">';
  const samplePage = '<div class="sidebar"><a id="highres" href="/sample/display.jpg">Download larger version</a></div>';
  const expected = {
    url: "https://yande.re/image/full.png",
    width: 2000,
    height: 3000,
    bytes: 4500000,
    md5: "12345678901234567890123456789012",
  };
  expect(parsePostPage(metadata + pngPage, pageUrl).original).toEqual(expected);
  expect(parsePostPage(metadata + samplePage, pageUrl).original).toEqual(expected);
});

test("ignores a five percent dimension difference and updates larger matches from report", async () => {
  expect(
    isRemoteLarger(
      { width: 100, height: 100, bytes: 1000 },
      { width: 105, height: 105, bytes: null },
    ),
  ).toBe(false);
  expect(
    isRemoteLarger(
      { width: 100, height: 100, bytes: 1000 },
      { width: 106, height: 100, bytes: null },
    ),
  ).toBe(true);
  expect(isRemoteLarger(
    { width: 100, height: 100, bytes: 1000 },
    { width: 100, height: 100, bytes: 1051 },
  )).toBe(true);
  expect(isRemoteLarger(
    { width: 100, height: 100, bytes: 1000 },
    { width: 94, height: 94, bytes: 5000 },
  )).toBe(false);

  const directory = await mkdtemp(join(tmpdir(), "similar "));
  try {
    const sourcePath = join(directory, "local.ppm");
    const localBytes = ppm(32);
    const originalBytes = ppm(64);
    await Bun.write(sourcePath, localBytes);
    let corruptDownload = true;
    const calls: Array<{ url: string; method: string; body?: string }> = [];
    const fetcher = async (...[input, init]: Parameters<typeof fetch>) => {
      const url = String(input);
      const method = init?.method ?? "GET";
      calls.push({ url, method, body: typeof init?.body === "string" ? init.body : undefined });
      if (new URL(url).pathname === "/post/similar.json") {
        const body = JSON.parse(String(init?.body)) as { url: string };
        expect(body.url).toStartWith("data:image/png;base64,");
        return Response.json({ response: { search_id: "mock-search" } });
      }
      if (url.includes("/post/similar?search_id=")) {
        return new Response(
          `<div class="similarity"><a href="/post/show/123"><img src="/data/123.jpg"></a></div>`,
          { headers: { "content-type": "text/html" } },
        );
      }
      if (url.endsWith("/data/123.jpg"))
        return new Response(localBytes, { headers: { "content-type": "image/jpeg" } });
      if (url.endsWith("/post/show/123"))
        return new Response(
          `<li class="tag-type-artist"><a href="/post?tags=artist%3Aexample">artist:example</a></li><li class="tag-type-copyright"><a href="/post?tags=copyright%3Aseries">copyright:series</a></li><li class="tag-type-character"><a href="/post?tags=character%3Ahero">character:hero</a></li><div class="sidebar"><div id="stats"><ul><li>Size: 64x64</li></ul></div><a id="highres-show" href="https://yande.re/original/123.png">View larger version</a></div><img id="image" src="/sample/123.jpg">`,
        );
      if (url.endsWith("/original/123.png"))
        return new Response(corruptDownload ? "<html>Error</html>" : originalBytes);
      return new Response("not found", { status: 404 });
    };

    const report = await searchImages(sourcePath, {
      baseUrl: "https://yande.re",
      fetcher,
      cargoCwd: import.meta.dir,
    });
    expect(report.items).toHaveLength(1);
    const item = report.items[0]!;
    expect(item.status).toBe("matched");
    expect(item.similarity).toBe(100);
    expect(item.remoteLarger).toBe(true);
    expect(item.tags).toEqual({
      authors: ["example"],
      origins: ["series"],
      characters: ["hero"],
    });
    expect(item.path).toContain("[example](series)hero-");
    expect(await Bun.file(sourcePath).exists()).toBe(false);
    expect(calls.some((call) => call.method === "POST")).toBe(true);

    const jsonPath = join(directory, "report.json");
    const htmlPath = join(directory, "report.html");
    item.original!.url = "https://yande.re/sample/display.jpg";
    await writeReports(report, jsonPath, htmlPath);
    expect(await Bun.file(htmlPath).text()).toContain("可更新高清图");
    expect(await updateReport(jsonPath, { fetcher })).toEqual({ updated: 0, failed: 1 });
    expect(await Bun.file(item.path).bytes()).toEqual(localBytes);
    corruptDownload = false;
    const result = await updateReport(jsonPath, { fetcher });
    expect(result).toEqual({ updated: 1, failed: 0 });
    expect(await Bun.file(item.path).bytes()).toEqual(originalBytes);
    const updated = JSON.parse(await Bun.file(jsonPath).text()) as SearchReport;
    expect(updated.items[0]!.local.width).toBe(64);
    expect(updated.items[0]!.updateAvailable).toBe(false);
    expect(await Bun.file(htmlPath).text()).toContain("已更新高清图");
    expect(await updateReport(jsonPath, { fetcher })).toEqual({ updated: 0, failed: 0 });
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
}, 180_000);

test("shares requests for equal files and invalidates cached results by content, threshold, refresh and expiry", async () => {
  const directory = await mkdtemp(join(tmpdir(), "similar-cache-"));
  const cacheDir = join(directory, "cache");
  const a = join(directory, "a.ppm");
  const b = join(directory, "b.ppm");
  const bytes = ppm(32);
  let uploads = 0;
  const fetcher = async (...[input, init]: Parameters<typeof fetch>) => {
    expect(new URL(String(input)).pathname).toBe("/post/similar.json");
    expect(init?.method).toBe("POST");
    uploads++;
    await Bun.sleep(30);
    return Response.json({ response: { search_id: "ok", posts: [] } });
  };
  const options = { cacheDir, rename: false, fetcher };
  try {
    await Promise.all([Bun.write(a, bytes), Bun.write(b, bytes)]);
    const cold = await searchImages(directory, options);
    expect(cold.items.map((i) => [i.path, i.status])).toEqual([[a, "no-match"], [b, "no-match"]]);
    expect(uploads).toBe(1);
    expect((await searchImages(directory, options)).items).toEqual(cold.items);
    expect(uploads).toBe(1);

    bytes[bytes.length - 1] = 255;
    await Bun.write(a, bytes);
    await searchImages(directory, options);
    expect(uploads).toBe(2);
    await searchImages(a, { ...options, threshold: 99 });
    await searchImages(a, { ...options, refresh: true });
    expect(uploads).toBe(4);
    const db = new Database(join(cacheDir, "similar-v1.sqlite3"));
    try {
      db.exec("UPDATE searches SET expires = 0");
    } finally {
      db.close();
    }
    await searchImages(a, options);
    expect(uploads).toBe(5);
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
}, 180_000);

test("retries an IQDB timeout by search ID and leaves failed or changing inputs out of the cache", async () => {
  const directory = await mkdtemp(join(tmpdir(), "similar-retry-"));
  const source = join(directory, "input.ppm");
  const bytes = ppm(32);
  const modified = bytes.slice();
  modified[modified.length - 1] = 255;
  let mode: "timeout" | "change" | "ok" = "timeout";
  const calls: string[] = [];
  const fetcher = async (...[input, init]: Parameters<typeof fetch>) => {
    const url = new URL(String(input));
    const method = init?.method ?? "GET";
    calls.push(method);
    if (method === "GET") {
      expect(url.pathname).toBe("/post/similar.json");
      expect(url.searchParams.get("search_id")).toBe("mock-search");
      expect(init?.body).toBeUndefined();
      if (mode === "change") await Bun.write(source, modified);
    }
    const error = method === "POST" || mode === "timeout" ? [{ message: "Timed out" }] : [];
    return Response.json({ response: { search_id: "mock-search", error, posts: [] } });
  };
  const options = { cacheDir: directory, rename: false, fetcher };
  try {
    await Bun.write(source, bytes);
    expect((await searchImages(source, options)).items[0]?.error).toContain("Timed out");
    mode = "change";
    expect((await searchImages(source, options)).items[0]?.error).toContain("已变更");
    await Bun.write(source, bytes);
    mode = "ok";
    const success = await searchImages(source, options);
    expect(success.items[0]?.status).toBe("no-match");
    expect((await searchImages(source, options)).items).toEqual(success.items);
    expect(calls).toEqual(["POST", "GET", "POST", "GET", "POST", "GET"]);
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
}, 180_000);
