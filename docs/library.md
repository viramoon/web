# 研究资料的受控离线导入

授权的读取器只把选定内容写入暂存目录。Web 在收到管理员请求时读取本机快照。两端都没有远程搜索或按标题猜测文件的功能。原件、导出、索引、许可、来源定位和研究卡全部按私有数据管理。接口行为见 [API](api.md#私有研究资料库)，取舍见 [ADR-0004](adr/ADR-0004-library-sources.md)。

## 用合成数据走通

在非生产 Linux 主机用 Python 3.11 以上版本和系统 IANA 时区库运行。并发控制使用本地文件系统上的 `flock`、`fsync` 和同目录原子替换。下列命令在 Web 仓库运行。发布包只需安装 [research_library.py](../scripts/research_library.py) 这一个文件，替换 `TOOL` 的绝对路径即可。`tests/` 只生成合成示例。

~~~sh
umask 077
DEMO="$(mktemp -d)"
TOOL="$PWD/scripts/research_library.py"
python3 -I -B tests/test_research_library_sources.py --sample "$DEMO"
SOURCE="$DEMO/exports/manifest.json"
POLICY="$DEMO/authorized/access.json"
DEST="$DEMO/published/library.json"
python3 -I -B "$TOOL" --dry-run "$SOURCE" "$DEST" --policy "$POLICY"
python3 -I -B "$TOOL" --publish "$SOURCE" "$DEST" --policy "$POLICY"
python3 -I -B "$TOOL" --verify "$DEST" --policy "$POLICY"
~~~

示例已发布过一次。预期为一篇、两区、三行、一张卡，增删改均为零，重发返回 `unchanged`，回读返回 `verified`。合成许可只准显示。用 `--typed` 导出计算输入会被拒绝。合成表的两个区域各自指定表头，覆盖前导空行、说明、百分比、精确小数、长编号与公式样式文本。完整可运行结构在 [example](../tests/test_research_library_sources.py) 中。

## 授权和读取边界

1. 由资料管理者逐项确认只读范围、使用目的、允许的衍生用途和到期点。快照用于管理员阅读，导出计算输入需单独许可。操作员在独立的 `library-access.v1` 记录 `valid_until` 和 `sources`。到期点采用 UTC 整秒 `YYYY-MM-DDTHH:MM:SSZ`。每项填写 `parent_id`、`file_id`、`tab` 或 `gid` 之一，以及布尔值 `display`、`derive`。同一个文件与标签最多声明一次，拒绝项也参与去重。缺省不授权。此文件只反映已经核对的许可，工具不签发权限，不读取云端 ACL。
2. 每批按父目录分页列出原件，对照目录、文件 ID、文档标签或工作表 gid。标题仅供复查。相同显示名可以对应不同身份。重复身份或无法确认的同名项须隔离，先以核验后的清单重跑。移动目录、改名或重排后重新确认身份、修订和区域。不得移动、编辑、评论或共享原件。快捷方式、站点备份和主机安装用的同步配置均不参与读取。
3. 用获准的结构化读取器选取 Docs 的指定标签和 Sheets 的单独页签。读取前后核实修订、父目录与标签未变。Sheets 的范围请求要对照页签元数据，将原始行列坐标补齐，使用显示字符串。不确定是否跨修订时丢弃本次暂存结果。对每个原始导出文件按字节计算小写 SHA-256，独立复核来源。自填相同的 ID 和摘要不能证明来源可信。
4. 暂存、许可、发布、计算用四个物理隔离的私有目录，各自 0700，普通文件 0600，同一运行用户持有。命令使用绝对路径，禁止软硬链接、公共静态目录、仓库、诊断与自动备份。计算输入、正式报告、策略、历史主副本、凭据、灾备分别按自己的许可管理。不要把真实导出或输出摘要写进日志。示例与调试仅用合成数据。

## 版本化输入

`library-sources.v2` 的顶层键为 `schema`、`target_version`（整数 2）、`as_of`（UTC 截止日）、`sources` 和 `cards`。JSON 使用 UTF-8。禁止重复键、额外配置和执行指令。

| 对象 | 必填项及约束 |
| --- | --- |
| 来源 | 一个身份一项，含与许可一致的身份字段，`kind` 为 `kol` 或 `strategy`，`revision` 为已核修订，`cutoff_ns` 为数据实际可见截止点。`input` 为清单同目录单一文件名，`sha256` 为该文件的原始字节摘要。`views` 给出阅读区域 |
| 导出 | 身份字段与 `observed_revision` 再次核对清单。另含原始 `title` 和 `body` 或 `values`。文档保留选中标签的结构化 `body.content`，表格使用从 A1 对齐的显示值二维数组，元素为字符串或空值。说明和前导空行须保留坐标，尾部预留区可裁剪 |
| 阅读区 | 全局稳定且唯一的 `id`、阅读 `title` 与 `role`。文档只有一个 `body` 区。连续的文内标题按换行排列，结尾的独立标题单列一节。读取器须先把文本投影成 Docs 段落和矩形表，批注、图片与样式留在原件。每个结构节点只允许一种内容。表格可省略 `rows` 和 `columns`，若给出须为与实际矩形一致的整数。嵌套或合并单元格、冲突结构、声明与实表不符等情况均隔离 |
| 表格区 | `role` 为 `data`、`guide` 或 `view`。`description` 记录口径或区域前说明。`first_column`、`first_row`、`last_row` 从 1 起算，包含终点，区域不得相交。`header_row` 在数据之前，只有导读允许 0，此时用列字母核对。`columns` 指定连续列，`date_column`、`category_column` 可选并指向展示列名 |
| 列 | `label` 对应原始表头，重名列用互异的 `name` 消歧。`kind` 可用 `text`、`identifier`、`decimal`、`percent`、`date`。`unit` 显式给出，百分数用 `%`。`zone` 为 `UTC`、`Etc/UTC` 或系统与 Web 共用的 IANA 大区地名，例如 `America/New_York`。非日期可留空。拒绝机器本地别名。`missing` 为逐字匹配的空值串数组，数值零和百分数零均不可声明为缺失 |
| 研究卡 | `research_id`、单调递增的整数 `version`、`template`、`as_of_ns`、`documents` 和 `tables` 关联具体条目。`hypothesis`、`formula`、`baseline`、`calendar`、`cutoffs`、`freeze_rule` 说明样本、假设、公式、基准、日历、窗口切分和冻结规则。`cost_bps` 为精确基点字符串。`counterexamples` 至少一项，`data_gaps` 记录缺失资料，含未知成本。状态 `status` 仅允许 `historical`、`awaiting_data` 或 `refuted`，待数据必须列明缺口 |

来源和卡片的时点为正的 UTC 纳秒十进制字符串。映射中的延迟可以为零。来源时点不能晚于关联卡，二者均不超过现在和截止日。模板名限 `prediction-audit-v1`、`drawdown-audit-v1`、`expiry-pricing-v1`、`intraday-direction-v1`、`event-surprise-v1`、`decision-window-v1`、`news-window-v1`。模板名只用于定位历史研究意图。新任务由 Google Drive 独立下发。导入不创建计划、不执行公式、不授权 Paper 或 Live。历史导入不等于独立复现。缺失成本不得当作零成本证据。

### 可选的研究映射

真实研究须另附[受限映射和样例](studies.md#为真实数据确认映射)。原有文字字段可以使用中文或完整口径说明，不能自动解释为可执行参数。只有明确添加 `study_scope` 才参与映射校验，变动须升版。缺省不改变现有卡的内容和摘要。

发布器把当前获准派生的原表范围摘要写入受管索引的 `derivable`，旧索引缺省为空。该集合只认显示与派生均获准的 `data` 区。收紧授权后先停发新任务，立即按当前许可重新发布并回读。即使刷新失败也先缩小既有派生范围。许可不能从旧归档回滚。服务器只为有映射的卡附加 `study_ready`，其值来自当前索引和阅读状态，文件不得自行声明。正文、导读和重复表不能替代原表。未授权的来源如需派生，须先由管理者另行核权。

### 多批次合并发布与就绪诊断

当研究资料按时间或修订分多批暂存（例如在基线批次之上追加增量来源与研究卡批次）时，可通过可重复的 `--merge-batch <BATCH_DIR_OR_MANIFEST>` 按时间/修订顺序合并编译，无需手拼总清单，也不会因单次增量发布覆盖丢弃早先批次的来源和研究卡。单批次调用语法与输出保持完全兼容。

~~~sh
python3 -I -B "$TOOL" --inspect-batches "$BASE_BATCH" --merge-batch "$DELTA_BATCH" "$DEST" --policy "$POLICY"
python3 -I -B "$TOOL" --dry-run "$BASE_BATCH" --merge-batch "$DELTA_BATCH" "$DEST" --policy "$POLICY"
python3 -I -B "$TOOL" --publish "$BASE_BATCH" --merge-batch "$DELTA_BATCH" "$DEST" --policy "$POLICY"
~~~

- **确定性合并与血缘保留**：跨批次按顺序合并 `sources` 与 `cards`，合并后的 `as_of` 取各批截止日的最大值。相同 `(id, version, digest)` 的来源或研究卡自动幂等去重并记入 `duplicates`；同一来源或研究卡出现更高版本且时点不回退时平滑升级，保留完整版本血缘（`lineage`），并将跨批次研究卡版本摘要一并核验与写入 `DEST.versions/index.json`（`library-history.v1`）。`--rollback <VERSION>` 原子回滚到历史完整快照的流程保持不变。
- **冲突失败关闭（fail-closed）**：若跨批次或与 `DEST` 既有历史索引出现相同 `(id, version)` 但 `digest` 不同、版本回退（`version_downgrade`），或底层引用来源已升版而依赖它的研究卡未同步升版（`unbumped_card_dependency`），命令一律以 `revision_conflict` 失败关闭并返回结构化 `conflicts` 列表（仅含受控代号、批次序号与版本号，绝不输出私有目录路径、文件 ID、URL、正文或原始摘要），既有已核验阅读副本保持不变。
- **`study_scope` 就绪诊断**：`--inspect-batches`（可省略或附上 `DEST`）与多批次 `--dry-run` 返回 `batches`、`sources`、`duplicates`、`upgraded`、`conflicts`、`missing_study_scope` 及 `readiness`。未声明 `study_scope` 的研究卡会被显式标记为 `missing_study_scope`（`study_ready: null`），说明依据 [ADR-0005](adr/ADR-0005-study-evidence.md) 为何在维护者显式补齐 `study_scope` 并升版前 Web 不会赋予 `study_ready`；已声明 `study_scope` 的研究卡则按 `historical` 状态、无 `data_gaps`、`data` 表非空及 `derive` 授权逐项诊断 `study_ready` 为 `true` 或 `false` 的阻塞原因，且绝不在磁盘 `library.json` 中写入 `study_ready`。
分批检查和发布也会核对已核验归档中的来源身份、修订、全部视图摘要和截止时点。研究卡升版时不能回退 `as_of_ns`。出现冲突返回 `revision_conflict` 并保留当前副本。相同内容可重复发布，恢复旧副本使用显式 `--rollback`。


## 对账、发布和回读

`--dry-run` 只在本机核对许可、导出摘要、定位、区域、类型、预算、卡版本和历史，返回计数及是否已有同版本。空白行在选定区域内保留原位。行数包含导读与重复视图，不代表独立样本。拒绝超过 6 MiB 的单项导出、累计超过 24 MiB 的有效原始导出，阅读快照仍按 6 MiB、100 篇、100 表、每表 48 列及 20,000 行、全库 240,000 个数据单元格限制。大规模事件与行情留在独立研究存储。

`--publish` 和 `--rollback` 在目标目录加独占锁，Web 与只读命令使用共享锁。写入期间 Web 快速返回 503。每次变更先移除旧发布的读取凭据并同步目录，再读取标记、许可和来源。缩短许可后先收紧旧副本及当前索引，再处理新导出。发布前、回读后及转换失败时均复核授权，失效或无法确认则关闭访问。每次重核导出字节，复用版本、字段、范围和类型均未变的已验证阅读区。清单来源顺序和暂存文件名不影响版本。精确来源摘要绑定阅读内容、定位、原始导出摘要、修订、时点和列规则。`card_digest` 为卡片正文与所列文档、表格的有序来源摘要共同计算的 SHA-256。编码为排序键、紧凑 UTF-8 JSON。绑定内容变化必须升卡版本。同一逻辑版本写入不同内容，或新快照夹带低于已知最高版本的旧卡，均报 `revision_conflict`。显式回滚后可幂等重发当前完整版本。

`DEST.versions/` 保存不可变版本。私有 `index.json` 用 `library-history.v1` 登记当前版本、许可范围、卡历史、选择条件、索引校验值和各归档的完整字节摘要。逻辑版本不随重发或续期变化。归档的完整摘要还覆盖原始生成时间与原始期限，恢复时先核验，再应用当前许可。索引缺失、损坏或归档目录与清单不符时关闭读取。只有空目录可初始化。早期未发布试验索引须在另一个空目录从获准导出重建。不要把目录、索引、URL、正文及摘要写入日志。

受管 v2 必须保留整套文件。`DEST.readable` 是发布工具的本地读取凭据，格式为 `library-readable.v1`，只反映一次经过核对的发布。它绑定实际快照、索引、当前归档的完整字节摘要和许可期限。当前索引还独立绑定展示字节及期限。Web 在共享锁内核对这些文件、状态标记的属主、0600 权限、单链接和结构。许可文件留在独立目录，Web 无需读取。凭据不授予新的权利。v1 仍使用独立单文件。

事务先写 `next.json`，再写版本文件。阅读副本替换后按字节回读并确认许可，写入与将要提交的索引匹配的读取凭据，最后提交索引。变更前先撤下旧凭据，即使标记写入失败或进程中止也不会仅凭旧状态继续展示。普通数据刷新失败时，只有旧版本和许可重新核验成功才恢复其读取凭据。缺少凭据、索引损坏、部分恢复旧快照、目录中存在待提交索引或撤回清单时均停止对外读取。

暂存文件优先使用 Linux 匿名文件，挂入目标目录前先同步内容。在不支持的文件系统使用排他创建的目标专属文件。暂存名同时关联目标与内容摘要。中断后由下一次显式发布或回滚在锁内核对归属、接续已生效的索引并清理可确认的未提交版本。未知文件不自动删除。`--verify` 只核对当前许可、所选归档、快照及读取凭据，不修改事务。若进程恰在索引替换前退出，核验可能已能匹配完整临时索引，但 Web 仍须等索引提交后才可读。重发后再检查受保护的 HTTP 响应。

首次接入将 `WEB_RESEARCH_LIBRARY_FILE` 指向 `DEST` 并按部署流程重启 Web。管理员访问 `/research-library`，检查 `GET /api/v1/research/library` 的截止日、来源、区域、显示精度和研究卡。前端按文本显示，退出后清空私有视图。旧前端只支持 v1 时保持使用[独立的 v1 文件](../RUNBOOK.md#私有研究资料库)，等客户端和 Web 均支持 v2 后再切换。不得把旧服务直接指向受时限和撤权标记管理的目录。

## 回滚、撤权与诊断

| 结果 | 操作 |
| --- | --- |
| `source_changed`、`duplicate_source`、`overlapping_ranges`、`invalid_export`、`source_unavailable` | 复核原件身份、修订、表头、权限与摘要，重新导出。原有获准副本仍可读，状态来自 `DEST.status` |
| `limit_exceeded`、`revision_conflict`、`use_rollback` | 缩小授权阅读集、补正确的卡版本或显式回滚已有版本。不要改大容量上限 |
| `history_corrupt`、`publication_failed`、`version_missing` | 停止写入，复核空间、属主、权限和索引。只有仍获准且摘要一致的历史可恢复。必要时在独立新目录从核准材料重建 |
| `published_pending_recovery` | 阅读副本已替换并回读，但最终索引或目录同步未确认。命令返回码 2，保留现场，按同一获准输入重新发布，再用 `--verify` 核对。存在 `publication_pending` 标记时服务停读 |
| `catalog_unavailable`、`status_unavailable` | 无法确认历史或标记。停读后在受控目录检查索引、事务文件和完整归档。损坏时从仍获准的材料向独立空目录重建。禁止手改索引、清空标记或复用未知文件 |
| `access_unavailable`、过期或撤权 | 立即停止访问。读取服务不轮询云端授权。主动撤权时先停同步并撤下许可，立即运行 `--revoke`。到期后 Web 自行拒绝。许可损坏导致发布关闭读取，确认后重发或撤销 |
| `withdrawal_pending` | 撤回尚未完成。保持同步关闭，核实磁盘、目录及权限后重试 `--revoke`，不要覆盖记录 |
| `revoked_with_quarantine` | 已撤下可确认归属的副本。仍有未知文件或损坏的读取凭据，保留隔离，由资料管理者核实来源再依许可处置 |
| `stop_service_required` | 无法确认读取凭据已失效，也无法可靠写入阻断标记。立即按运维手册停止对外提供该实例，排除存储故障，重新撤回并核对管理员不可读后再恢复服务 |
| `library_unconfigured`、`library_unavailable` | 核对路径、私有权限、期限、状态文件、快照与并发。Web 只给固定错误，不泄露内部路径。无效状态和关闭标记均拒绝读取 |

仅在仍有完整许可时，从私有索引选取已核准的 `VERSION`。以下为互相独立的管理操作。

~~~sh
python3 -I -B "$TOOL" --rollback "$VERSION" "$DEST" --policy "$POLICY"
python3 -I -B "$TOOL" --verify "$DEST" --policy "$POLICY"
python3 -I -B "$TOOL" --revoke "$DEST"
~~~

`--dry-run` 和 `--verify` 不撤权也不更新状态。`--publish` 与 `--rollback` 发现历史范围缩小或许可过期时，执行与 `--revoke` 相同的关闭操作。先撤下读取凭据，再把待清理文件与摘要写入 `DEST.versions/withdrawal.json`，持久化拒绝标记后逐项核实、删除。再次撤回时允许清单内文件已缺失，但不移除被其他内容替换的文件。目录同步后才移除撤回清单。保留标记，不手工删除。遇到损坏先阻断，再由管理者核查残留。导出原件、计算输入、报告和其他备份必须按各自许可另行处理。从备份恢复时保持目录离线，按当前权限从受控导出重新发布并回读，不能仅凭历史凭据重新开放。

## 独立计算输入和旧包核对

`--typed` 需要每个数据来源均有 `display` 与 `derive`，目标文件必须还不存在。`library-values.v1` 仅输出 `data` 区、来源定位、列规则、阅读版本和有效期。百分数去掉百分号并保留百分单位，小数去千分位且保留小数位，两者仍为字符串。日期要求 `YYYY-MM-DD`，编号不转数值，声明的缺失值才转 `null`。调用方使用 Decimal，另行核实计算许可和数据时点。独立导出可以先于发布，不能证明当前卡已登记。接入研究任务前须另行核对已发布阅读版本、来源、同版研究卡摘要和现行许可。

~~~sh
python3 -I -B "$TOOL" --typed "$SOURCE" "$NEW_VALUES" --policy "$POLICY"
python3 -I -B "$TOOL" --verify-archive "$ZIP" --sha256-file "$CHECKSUM"
~~~

旧阅读包须独立核对外部 SHA-256，`CHECKSUM` 是私有普通文件，只含小写十六进制摘要。将获准的离线包副本放入私有可写暂存目录，转换临时文件只放在其私有子目录内。命令核对包内摘要和成员边界，仅将 `source/` 的普通 JSON、CSV 文件按单层文件名暂存，重建后仅剔除 `published_at`，按规范 JSON 字节比较 `library.json`，区分整数、布尔值和小数。不托管 HTML，不执行附件。其他归档、脚本和批量历史不在此命令范围。合成回归见 `python3 -B -m unittest discover -s tests -p 'test_research_library*.py'` 和 `cargo test --locked research::tests::library`。
