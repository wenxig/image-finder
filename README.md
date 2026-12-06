# image-finder

## 图片相似度查重

安装 Bun 和 Rust（含 Cargo）后，在项目根目录运行：

```sh
bun install
bun index.ts dedupe ./test/example
bun index.ts dedupe "/path/to/images" --threshold 96 > matches.jsonl
```

首次运行会编译 Rust release 程序。macOS 需要 Xcode Command Line Tools，Windows 使用 Rust MSVC 工具链和 Visual Studio 的「使用 C++ 的桌面开发」组件。命令只读扫描指定目录的直属普通文件，按内容识别 JPEG、PNG、WebP、GIF、BMP、TIFF 和 PNM。动画只比较首帧。报告应写在图片目录外，每行 JSON 包含两个文件的绝对路径（`left`、`right`）和视觉相似度（`similarity`）。进度和解码错误写到标准错误。扫描成功的退出码为 0，有文件跳过时为 2，已读图片的匹配仍会输出。

Rust 最多并行解码 4 张图片，按显示方向和白色背景生成 32×32 RGB 缩略图。每对图片的得分由缩略图平均通道差和宽高比共同决定。阈值范围为 0 到 100，默认 96，降低阈值可找出差异更大的候选。100 表示缩略图特征及宽高比相同。适合查找重复保存、缩放、轻微编辑的同图，大幅裁剪或构图变化可能漏检。

指纹保存在系统用户缓存目录下的 `image-finder/fingerprints-v1.sqlite3`，也可通过 `IMAGE_FINDER_CACHE_DIR` 指定缓存目录。重复扫描时会检查文件元数据，新增或变更的图片重新解码，失败文件每次重试。更改阈值可复用同一份指纹。

每张图的指纹占 3 KiB，扫描 2,000 张图约需 6 MiB 指纹空间，另需并行解码的原图内存。每个无序文件对只比较一次，配对次数随图片数平方增长。

## yande.re 以图搜图

```sh
bun index.ts similar "./图片目录" --threshold 96 --json similar-report.json --html similar-report.html
bun index.ts update similar-report.json
```

`similar` 将图片缩放到最长边 128 像素，以 PNG data URL 上传到 Yande.re。上传响应包含完整候选列表时直接下载候选图，否则按 `search_id` 读取 HTML 结果页。IQDB 报告超时时，程序用同一 `search_id` 重试一次。Rust 逐张复核相似度，只对得分高于阈值的候选读取详情页的 artist、copyright 和 character 标签。程序按最高分匹配将图片命名为 `[作者](原作)角色-短哈希.扩展名`，同类标签用逗号连接，短哈希取本地图片 SHA-256 的前 8 位。加 `--no-rename` 可保留原名。

默认同时处理 8 张图片，`--jobs` 可设为 1 到 32。报告和重命名按输入顺序处理。成功完成的搜图结果（包括无匹配）按文件内容 SHA-256、服务地址和阈值缓存 24 小时。重复扫描会重新校验文件内容，命中缓存时可离线生成报告。`--refresh` 强制重新联网搜图。`IMAGE_FINDER_CACHE_DIR` 可指定 SQLite 缓存目录。

报告优先使用详情页左栏的原始 PNG 或原图查看地址。左栏只提供样图时，从页面内嵌数据读取全尺寸原图。远端原图的宽或高超过本地 5%，或宽高都在 5% 容差内且文件字节数超过 5% 时，JSON 和 HTML 报告会标记可更新。`update` 下载这些原图，校验文件后替换本地图，按实际格式调整扩展名，并刷新两份报告。`update --all` 可跳过 5% 的尺寸门槛。

`--json` 和 `--html` 可指定报告路径。默认写入当前目录的 `similar-report.json` 和 `similar-report.html`。`update` 默认沿用 JSON 记录的 HTML 路径，也可用 `--html` 指定。搜图或更新失败会写入报告，命令退出码为 2。

```sh
bun test
bun check
```

## 快速首次扫描

macOS 和 Windows 均可使用：

```sh
bun index.ts dedupe "./图片"
bun index.ts dedupe "./图片" --safe
```

默认使用快速模式，先采样图片顶部四分之一，对候选再采样高度 25% 到 50% 的区域，两轮均有相似候选的文件才做整图复核。JPEG 使用 MozJPEG 的 1/8 缩小解码并提前结束扫描线读取，普通非交错 PNG 只解码到所需行。macOS 上 WebP 优先使用 Apple Image I/O 生成首帧缩略图，Windows 使用 Rust 解码器。快速解码不适用时回退到完整解码。预筛指纹单独缓存。

预筛门槛比指定阈值低 6 分；进入复核的文件使用与安全模式相同的整图评分。任一采样区域被替换、遮挡或加上大段文字时，快速模式可能漏掉整图相似的配对。需要完整查找时加上 `--safe`。快速模式只检查预筛所读的图像区域，只有进入复核的图片才会检查剩余像素是否可解码。

## 交互式核验

```sh
bun index.ts review "/path/to/images" matches.jsonl
```

打开终端显示的本机网址。每页并排显示一对图片，可点击查看原图，或直接翻页保留两张。选择删除左图或右图并确认后，会永久删除对应文件，并移除所有涉及它的候选。重新载入同一报告时会跳过已删除的文件。按 Ctrl+C 关闭服务。
