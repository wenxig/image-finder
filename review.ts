import { lstatSync, unlinkSync } from "node:fs";
import { basename, dirname, resolve } from "node:path";

type Pair = { left: string; right: string; similarity: number; id: number };
const esc = Bun.escapeHTML;

export async function review(directory: string, report: string) {
  const root = resolve(directory);
  const lines = (await Bun.file(report).text()).split(/\r?\n/);
  const files = new Map<string, string>();
  function signature(path: string) {
    const s = lstatSync(path, { bigint: true, throwIfNoEntry: false });
    return s?.isFile()
      ? [s.dev, s.ino, s.size, s.mtimeNs].join(":")
      : undefined;
  }
  let pairs: Pair[] = [];
  for (const [id, line] of lines.entries()) {
    if (!line.trim()) continue;
    const { left, right, similarity } = JSON.parse(line);
    for (const path of [left, right]) {
      if (
        typeof path !== "string" ||
        resolve(path) !== path ||
        dirname(path) !== root
      )
        throw new Error(`第 ${id + 1} 行的图片不在指定目录内`);
      if (!files.has(path)) {
        const stamp = signature(path);
        if (stamp) files.set(path, stamp);
      }
    }
    if (left === right || !Number.isFinite(similarity))
      throw new Error(`第 ${id + 1} 行候选无效`);
    if (files.has(left) && files.has(right))
      pairs.push({ left, right, similarity, id });
  }
  pairs.sort((a, b) => b.similarity - a.similarity);
  const token = crypto.randomUUID();
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch(req, server) {
      const url = new URL(req.url);
      if (url.host !== server.url.host)
        return new Response(null, { status: 403 });
      const action = /^\/(image|delete)\/(\d+)\/(left|right)$/.exec(
        url.pathname,
      );
      if (action) {
        const pair = pairs.find((p) => p.id === Number(action[2]));
        if (!pair)
          return new Response("候选已移除，请返回并刷新。", { status: 410 });
        const path = pair[action[3] as "left" | "right"];
        if (
          action[1] === "image" &&
          req.method === "GET" &&
          signature(path) === files.get(path)
        )
          return new Response(Bun.file(path), {
            headers: {
              "Content-Security-Policy": "sandbox; default-src 'none'",
              "X-Content-Type-Options": "nosniff",
            },
          });
        if (
          action[1] !== "delete" ||
          req.method !== "POST" ||
          req.headers.get("origin") !== server.url.origin ||
          url.searchParams.get("key") !== token
        )
          return new Response(null, { status: 403 });
        if ([pair.left, pair.right].some((p) => signature(p) !== files.get(p)))
          return new Response("文件已变更，已取消删除。请重新启动核验。", {
            status: 409,
          });
        const index = pairs.indexOf(pair);
        unlinkSync(path);
        pairs = pairs.filter((p) => p.left !== path && p.right !== path);
        return Response.redirect(
          new URL("/?page=" + Math.min(index + 1, pairs.length), url).href,
          303,
        );
      }
      if (req.method !== "GET" || url.pathname !== "/")
        return new Response(null, { status: 404 });
      const page = Math.min(
        pairs.length,
        Math.max(1, parseInt(url.searchParams.get("page") ?? "1", 10) || 1),
      );
      const pair = pairs[page - 1];
      function card(p: Pair, side: "left" | "right") {
        const label = side === "left" ? "左图" : "右图";
        const name = esc(basename(p[side]));
        const image = `/image/${p.id}/${side}`;
        return `<section><a href="${image}" target="_blank" rel="noopener"><img src="${image}" alt="${name}"></a><h2>${name}</h2><form method="post" action="/delete/${p.id}/${side}?key=${token}" data-name="${name}"><button>删除${label}</button></form></section>`;
      }
      return new Response(
        `<!doctype html><html lang="zh-CN"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>图片查重核验</title><style>
      body{margin:3vw;color:#eee;background:#17191c;font:16px Inter,system-ui,sans-serif}header,nav,main{display:flex;align-items:center;gap:1rem}header{justify-content:space-between;flex-wrap:wrap}main{align-items:stretch}section{flex:1;min-width:0}img{width:100%;height:58vh;object-fit:contain;background:#101113}h1{font-size:1.5rem}h2{font-size:1rem;overflow-wrap:anywhere}a{color:#a6d4ef}button{padding:.6rem 1rem;color:#ffd1ce;background:#4a2829;border:1px solid #976361;border-radius:5px;cursor:pointer}@media(max-width:600px){main{display:block}img{height:30vh}}
      </style><header><h1>图片查重核验</h1><nav>${page > 1 ? `<a href="?page=${page - 1}">上一对</a>` : ""} ${page} / ${pairs.length} ${page < pairs.length ? `<a href="?page=${page + 1}">下一对</a>` : ""}</nav></header>
      ${pair ? `<p>相似度 ${pair.similarity.toFixed(2)}</p><main>${card(pair, "left")}${card(pair, "right")}</main>` : "<p>没有待核验的候选。</p>"}
      <script>document.addEventListener('submit',e=>{if(!confirm('永久删除这张图片？\\n'+e.target.dataset.name))e.preventDefault()})</script></html>`,
        {
          headers: {
            "Content-Type": "text/html; charset=utf-8",
            "Cache-Control": "no-store",
            "X-Frame-Options": "DENY",
          },
        },
      );
    },
  });
  console.log(`核验地址 ${server.url}（${pairs.length} 对）`);
  return server;
}
