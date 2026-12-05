import { expect, test } from "bun:test";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

test("reports scaled copies and continues after an unreadable file", async () => {
  const dir = await mkdtemp(join(tmpdir(), "image finder "));
  try {
    for (const size of [32, 64]) {
      const pixels = Buffer.alloc(size * size * 3);
      for (let y = 0; y < size; y++) {
        for (let x = 0; x < size; x++) {
          const offset = (y * size + x) * 3;
          pixels[offset] = x < size / 2 ? 200 : 10;
          pixels[offset + 1] = y < size / 2 ? 30 : 220;
        }
      }
      await Bun.write(
        join(dir, size + ".ppm"),
        Buffer.concat([Buffer.from(`P6\n${size} ${size}\n255\n`), pixels]),
      );
    }
    await Bun.write(
      join(dir, "other.ppm"),
      Buffer.concat([Buffer.from("P6\n32 32\n255\n"), Buffer.alloc(3072, 255)]),
    );
    await Bun.write(join(dir, "0.png"), "broken");
    const scan = (...args: string[]) =>
      Bun.spawnSync(
        [
          process.execPath,
          join(import.meta.dir, "index.ts"),
          "dedupe",
          dir,
          ...args,
        ],
        { env: { ...process.env, IMAGE_FINDER_CACHE_DIR: join(dir, "cache") } },
      );
    const result = scan("--safe");
    expect(scan().stdout.toString()).toBe(result.stdout.toString());
    expect(result.exitCode).toBe(2);
    expect(result.stderr.toString()).toContain("0.png");
    expect(JSON.parse(result.stdout.toString())).toEqual({
      left: join(dir, "32.ppm"),
      right: join(dir, "64.ppm"),
      similarity: 100,
    });
    const repeated = scan("--safe", "--threshold", "100");
    expect(repeated.stderr.toString()).toContain("复用 3 张");
    expect(repeated.stdout.toString()).toBe(result.stdout.toString());

    const replacement = Buffer.concat([
      Buffer.from("P6\n32 32\n255\n"),
      Buffer.alloc(3072, 255),
    ]);
    await Bun.write(join(dir, "32.ppm"), replacement);
    await rm(join(dir, "other.ppm"));
    const changed = scan("--safe");
    expect(changed.stderr.toString()).toContain("复用 1 张");
    expect(changed.stdout.toString()).toBe("");
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
}, 180_000);
