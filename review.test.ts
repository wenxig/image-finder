import { expect, test } from "bun:test";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { review } from "./review";

test("pages pairs and removes only the chosen file and its related pairs", async () => {
  const dir = await mkdtemp(join(tmpdir(), "review-"));
  try {
    const a = join(dir, "a.png"),
      b = join(dir, "b.png"),
      c = join(dir, "c.png");
    for (const path of [a, b, c]) await Bun.write(path, "fixture");
    const report = join(dir, "pairs.jsonl");
    await Bun.write(
      report,
      [
        [a, b],
        [c, b],
      ]
        .map(([left, right]) => JSON.stringify({ left, right, similarity: 99 }))
        .join("\n"),
    );
    const server = await review(dir, report);
    try {
      const page = await (await fetch(server.url)).text();
      expect(page.match(/<img /g)).toHaveLength(2);
      expect(page).toContain("1 / 2");
      const second = await (await fetch(new URL("?page=2", server.url))).text();
      expect(second).toContain("c.png");
      const action = page.match(/action="(\/delete\/0\/right[^"]+)"/)![1]!;
      const result = await fetch(new URL(action, server.url), {
        method: "POST",
        headers: { origin: server.url.origin },
      });
      expect(await result.text()).toContain("没有待核验");
      expect(await Bun.file(b).exists()).toBe(false);
      for (const path of [a, c])
        expect(await Bun.file(path).exists()).toBe(true);
    } finally {
      await server.stop(true);
    }
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});
