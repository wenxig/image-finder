import { review } from "./review";
import { resolve } from "node:path";
import { parseArgs } from "node:util";

const usage =
  "用法：bun index.ts dedupe <文件夹> [--threshold 96] [--safe]\n或：bun index.ts review <文件夹> <matches.jsonl>\n每行输出一对相似图片（JSON）。阈值范围 0–100，越高越严格。";

async function main([command, ...args]: string[]): Promise<number> {
  if (command === "--help" || command === "-h") {
    console.log(usage);
    return 0;
  }
  if (command === "review") {
    if (args.length !== 2) throw new Error(usage);
    await review(args[0]!, args[1]!);
    return 0;
  }
  if (command !== "dedupe") throw new Error(usage);

  const { values, positionals } = parseArgs({
    args,
    allowPositionals: true,
    options: {
      "safe": { type: "boolean" },
      threshold: { type: "string", default: "96" },
      help: { type: "boolean", short: "h" },
    },
  });
  if (values.help) {
    console.log(usage);
    return 0;
  }
  const [directory] = positionals;
  if (!directory || positionals.length !== 1) throw new Error(usage);

  const threshold = Number(values.threshold);
  if (
    !values.threshold.trim() ||
    !Number.isFinite(threshold) ||
    threshold < 0 ||
    threshold > 100
  ) {
    throw new Error("--threshold 应为 0 到 100 的数字");
  }
  const worker = Bun.spawn(
    [
      "cargo",
      "run",
      "--release",
      "--locked",
      "--quiet",
      "--",
      resolve(directory),
      String(threshold),
      ...(values["safe"] ? [] : ["--fast"]),
    ],
    { cwd: import.meta.dir, stdout: "inherit", stderr: "inherit" },
  );
  return await worker.exited;
}

try {
  process.exitCode = await main(Bun.argv.slice(2));
} catch (error) {
  console.error(error instanceof Error ? error.message : error);
  process.exitCode = 1;
}
