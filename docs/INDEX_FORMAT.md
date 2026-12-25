# 搜索索引格式与实现规范（MVP）

> 目标：Everything 级查询延迟（2M 条目首屏 < 16 ms）、重启毫秒级加载、缓存体积尽量小且完全可控、构建可中断可续建。

## 1. 目录布局

`IndexOptions.data_dir` 就是索引根目录（app 传入 `craftools_core::paths::index_dir()` = `%LOCALAPPDATA%\Craftools\index`），`manifest.json` 与 `chunks/` 直接位于其下：

```
<data_dir>\
  manifest.json          # 原子替换（写 .tmp 再 rename）
  chunks\
    C_users.craftoolsc         # 一个 chunk 文件（示例）
    C_windows.craftoolsc
    D_workspace.craftoolsc
    ...
```

### manifest.json

```json
{
  "format": 1,
  "config_hash": "sha256 of (roots + enabled rules + whitelist)",
  "created_at": 1766000000,
  "chunks": [
    {
      "id": "d_workspace",
      "root": "D:\\",
      "top": "D:\\WorkSpace",
      "file": "chunks/d_workspace.craftoolsc",
      "entry_count": 208562,
      "name_bytes": 4639176,
      "file_size": 8810316,
      "crc32": "1a2b3c4d",
      "complete": true,
      "built_at": 1766000000
    }
  ]
}
```

- `config_hash` 不一致（根目录/排除规则变化）时：整份 manifest 作废并全量重建（当前实现；不复用旧 chunk）。
- 每个 `top` 是某个根下一级目录（如 `C:\Users`）或根自身（存放根目录下直接文件）。chunk 是该子树的完整快照，父目录索引在 chunk 内自洽。
- 文件内容变化：先把新 chunk 写到 `chunks/<id>.craftoolsc.tmp`，`crc32` 通过后 `fsync` + `rename` 覆盖旧文件，再原子更新 manifest。

## 2. Chunk 二进制布局（little-endian，所有段 8 字节对齐）

### Header（64 字节）

| 偏移 | 大小 | 字段 | 说明 |
| ---: | ---: | :--- | :--- |
| 0 | 8 | `magic` | `b"CRFTCHK1"` |
| 8 | 4 | `version` | `1` |
| 12 | 4 | `entry_count` | 本条记录的条目数 N（文件 + 目录） |
| 16 | 8 | `meta_off` | `name_meta: [u32; N]` 段偏移 |
| 24 | 8 | `name_off_off` | `name_off: [u32; N]` 段偏移 |
| 32 | 8 | `names_off` | 名字池 `[u8]` 偏移 |
| 40 | 8 | `names_len` | 名字池字节数 |
| 48 | 8 | `parent_off` | `parent: [u32; N]` 段偏移 |
| 56 | 8 | `file_size` | 文件总字节数（= 冷区结束处） |

### 段顺序（紧跟 64 字节 header，各段 8 字节对齐）

1. **热区**
   - `name_meta: [u32; N]`
     - bits 0..8：`name_len`（u8，字符数/字节数视编码，NTFS ≤ 255 足够）
     - bit 8：`is_dir`
     - bit 9：`is_ascii`（名字池该名字为纯 ASCII 1 B/字符；否则为 UTF-8）
     - bit 10：`hidden`；bit 11：`system`；bit 12：`readonly`
     - 其余保留为 0
   - `name_off: [u32; N]`：该条名字在名字池中的字节偏移
   - `names: [u8; names_len]`：名字池，按原始大小写存储（显示友好，不做小写折叠）；ASCII 名每字符 1 字节，非 ASCII 名使用 UTF-8
2. **冷区**
   - `parent: [u32; N]`：父条目在本 chunk 内的下标；顶层条目（chunk 的 `top` 目录或其直接文件）为 `u32::MAX`；根级文件 chunk 全部为 `u32::MAX`
   - `size: [u32; N]`：文件逻辑大小低 32 位；`u32::MAX` 表示 ≥ 4 GiB-1，溢出表见 `large_sizes`
   - `mtime: [u32; N]`：最后修改时间（Unix 秒，0 = 未知）；目录同样记录，用于启动对账
3. **溢出区（可选，位于冷区之后）**
   - `large_count: u32`（8 字节对齐填充后）
   - `large_entries: [(u32 entry_idx, u32 pad, u64 size)]` 共 `large_count` 条

### 单条成本

`4 (meta) + 4 (name_off) + name_len + 4 (parent) + 4 (size) + 4 (mtime) = 20 B + 名字字节`。

### meta 与名字读取示例（伪代码）

```
len = meta & 0xFF
is_dir = meta & (1 << 8) != 0
ascii = meta & (1 << 9) != 0
name_bytes = &names[name_off[i] as usize .. +len]   // ascii: 每字符 1 字节；否则 UTF-8
```

## 3. 构建算法

1. 为每个配置根枚举一级子项：每个一级目录一个 chunk 任务（`top = <root>\<child>`），根下直接文件归入 `top = <root>` 的 chunk；跳过重解析点（junction/symlink）与根下不存在/不可访问项。
2. 用 `rayon` 并行处理任务队列：
   - 深度优先遍历 `top` 子树，使用 `std::fs::read_dir` 或 `GetFileInformationByHandleEx(FileIdBothDirectoryInfo)`；对每个目录先 `symlink_metadata`/`file_type` 判断是否目录、是否重解析点；重解析点跳过。
   - 同一目录内为条目分配本地下标：目录条目先记入，随后递归其子项，父下标在递归时填入（先占位）。
   - 排除规则在每个目录进入前判断：整段目录名不区分大小写匹配 `DirName`；完整路径前缀匹配 `PathPrefix`（大小写不敏感）；命中后不进入该目录（该目录条目本身计入父目录但不再展开，子项不索引）。白名单路径优先放行。
3. 每个 chunk 构建完成后按第 2 节布局序列化写 `*.tmp` → 计算 `crc32`（crc32fast）→ rename → 更新 manifest（互斥锁保护，原子写）。
4. 已存在且 `complete = true` 且 `config_hash` 匹配的 chunk 直接复用（mmap）；未完成的 chunk 在启动时重扫。
5. 构建期间 `stats()` 实时更新已扫描/预计条目数；`search()` 只查已加载/已完成的 chunk，所以扫描早期即可搜到已建部分。

## 4. 查询语法（MVP）

- 词项以空格分隔：AND；`"两个词"` 引号内作为短语；`a|b` 或 `a | b` 表示 OR（顶层为 OR、组内为 AND）；`!term` 排除；`<...>` 分组未实现。
- 普通词项（未加引号、不含路径分隔符与通配符）：按**文件名**做智能匹配，质量从好到差分层：
  - 字面量 `0..2`：完全相等 / 前缀 / 子串（ASCII 折叠，名字池字节）；
  - 拼音 `3..4`：全拼、首字母、首字母与全拼混合、部分音节前缀；枚举多音字读音，`ü` 归一为 `v`（`lv`/`ls` 可匹配「绿色」）；从文件名首个有效字符开始为前缀，中间开始为子串；
  - 模糊 `5..6`（仅纯 ASCII 字母数字词项且长度 ≥3）：`5` 为单个 ASCII 字母数字段内、从段首开始的有序子序列，跳过字符数不超过 `len-1`（`chn`→`changelog`、`pwsh`→`powershell`、`repot`→`report`）；`6` 为长度 ≥4 时单段前缀的单个字符错漏/替换/相邻换位（`reprot`→`report`）。不跨单词拼子序列，避免无关结果噪声。
  - 多关键字组取各正向词项中最差质量；引号短语、含 `\`/`/` 的路径词项与通配符保持字面量匹配，不启用拼音/模糊。
  - 搜索分两阶段：第一阶段只做字面量 + 拼音并行扫描全部 chunk；仅当第一阶段零命中且存在可模糊词项时，第二阶段才只接受质量 ≥5 的模糊命中。拼音在查询时按需计算（仅非 ASCII 文件名查表），不改变 chunk/manifest 二进制格式与缓存体积。
- 含 `\` 或 `/` 的词项：匹配 **完整路径**（不区分大小写，`/` 归一为 `\`）。
- 名称与路径词项均支持通配符 `*`/`?`（`allow_wildcard` 已启用）。
- 过滤器：
  - `ext:pdf,jpg` — 扩展名（不带点，多个逗号分隔）
  - `size:>10mb`、`size:<100kb`、`size:1mb..10mb`（单位 b/kb/mb/gb，不区分大小写）
  - `dm:2026`、`dm:2026-12`、`dm:>2026-01-01` — 修改时间
  - `folder:` / `file:` — 仅目录 / 仅文件；可紧跟一个词项，如 `folder:src`
- 排序：匹配质量（字面量 0..2 > 拼音 3..4 > 模糊 5..6）为主排序键，质量相同按名称（不区分大小写）升序，再按路径决胜。
- 首屏只取 `limit` 条（默认 50–100）；支持多线程（rayon）并行分块扫描，各分片扫描后合并 TopK（当前实现不做提前剪枝）。

## 5. 实时增量（运行期）

- 每个根目录创建一个 `ReadDirectoryChangesW`（`bWatchSubtree = TRUE`，缓冲区 64 KB，`FILE_NOTIFY_CHANGE_FILE_NAME | DIRECTORY_NAME | SIZE | LAST_WRITE`）监听线程。
- 事件只做一件事：把受影响的目录路径放入“脏目录集合”（去重），150 ms 防抖后由后台工作线程：
  - 重新枚举该目录（一级条目），与内存 delta/快照中该目录的现有子项做 diff，更新 delta 层（新增 / 删除 / 改名 / 元数据更新）。
  - 溢出（`ERROR_NOTIFY_ENUM_DIR` 或读取到 0 字节）时把对应 `top` 标记为需要后台重扫。
- `search()` 同时扫描 mmap 快照与 delta：delta 中的删除集合过滤旧记录，新增/更新记录参与匹配。
- 持久化：delta 达到阈值（如 32,768 条修改）或程序优雅退出时，重写受影响的 chunk 并更新 manifest；异常退出丢失未落盘的 delta 由下次启动对账兜底。

## 6. 启动对账（软件关闭期间的变更）

- 快照加载后立即可用（毫秒级）；同时后台低优先级线程遍历所有已索引的目录路径，`GetFileAttributesExW` 读取目录 mtime（即 chunk 记录中目录条目的 `mtime`）：
  - mtime 未变：跳过；
  - mtime 变化：重新枚举该目录做 diff；
  - 目录已不存在：标记删除。
- 对账期间旧索引持续可搜，不阻塞、不全量重建。
- 只有 manifest 缺失/损坏、`config_hash` 变化（新增根删除旧 chunk）或用户点击“重建索引”才会重新全量扫描。

## 7. 大小预算（本机实测参考）

| 项目 | 数值 |
| :--- | :--- |
| 本机可访问条目（C+D） | 2,173,499（文件 1,726,193 / 目录 447,306） |
| 名字池 | 约 68.0 MiB（ASCII 占 99.79%，平均 32.7 字符/条） |
| 记录（20 B/条） | 约 41.5 MiB |
| 全量缓存（默认排除前） | 约 110 MiB |
| 默认排除后（约 80.5 万条） | 约 34.4 MiB |

## 8. 测试要求（craftools-index）

- 在临时目录构造树（含中文名、长名、嵌套、点开头、排除目录、白名单），验证：
  - 写入 chunk → 重新 `open` 从 mmap 加载 → 查询结果一致；
  - 排除规则与白名单生效；
  - 查询解析（引号、`!`、`|`、`ext:`、`size:`、`dm:`、路径片段）；
  - 改名/新建/删除在 watcher 防抖后可见（用 1–2 秒轮询等待）；
  - manifest 损坏/缺 chunk 时能回退重建而不崩溃。
- 提供 CLI 二进制 `craftools-index-cli`（`crates/craftools-index/src/bin/index_cli.rs`）：
  - `craftools-index-cli build --root C:\ --root D:\ --data <dir>`
  - `craftools-index-cli search <query> --data <dir> --limit 20 --bench`
  用于在真机验证耗时、条目数与缓存体积。
