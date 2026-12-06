import { Database } from "bun:sqlite";
import { mkdir } from "node:fs/promises";
import { homedir } from "node:os";
import { join } from "node:path";
import type { ImageInfo, SearchItem } from "./similar";

export type SearchEvidence = Pick<SearchItem, "matches" | "candidates">;
type CachedEvidence = SearchEvidence & { local?: Omit<ImageInfo, "path"> };

function cacheDirectory(): string {
  const home = homedir();
  const root = process.platform === "darwin"
    ? join(home, "Library", "Caches")
    : process.platform === "win32"
      ? process.env.LOCALAPPDATA ?? join(home, "AppData", "Local")
      : process.env.XDG_CACHE_HOME ?? join(home, ".cache");
  return process.env.IMAGE_FINDER_CACHE_DIR ?? join(root, "image-finder");
}

export async function openSearchCache(directory = cacheDirectory()) {
  await mkdir(directory, { recursive: true });
  const db = new Database(join(directory, "similar-v1.sqlite3"), { create: true });
  try {
    db.exec(`PRAGMA busy_timeout=5000;
      PRAGMA journal_mode=WAL;
      CREATE TABLE IF NOT EXISTS searches (
        key TEXT PRIMARY KEY, expires INTEGER NOT NULL, evidence TEXT NOT NULL
      ) WITHOUT ROWID;
      CREATE INDEX IF NOT EXISTS searches_expiry ON searches(expires);`);
    db.query("DELETE FROM searches WHERE expires <= ?").run(Date.now());
    const get = db.query<{ evidence: string }, [string, number]>(
      "SELECT evidence FROM searches WHERE key = ? AND expires > ?",
    );
    const put = db.query("INSERT OR REPLACE INTO searches VALUES (?, ?, ?)");
    return {
      read(key: string): CachedEvidence | undefined {
        try {
          const row = get.get(key, Date.now());
          if (!row) return;
          const parsed = JSON.parse(row.evidence);
          if (Array.isArray(parsed?.matches) && Array.isArray(parsed?.candidates)) return parsed;
        } catch (error) {
          console.error("读取搜图缓存失败", error);
        }
      },
      write(key: string, evidence: CachedEvidence) {
        try {
          put.run(key, Date.now() + 24 * 60 * 60 * 1000, JSON.stringify(evidence));
        } catch (error) {
          console.error("写入搜图缓存失败", error);
        }
      },
      close() { db.close(); },
    };
  } catch (error) {
    db.close();
    throw error;
  }
}
