# 10 分钟演示（DESIGN M4）

一条命令跑完 CLI 全流程；随后给出 GUI 走查脚本与对外演示话术。

## 前置条件

- Windows 10/11 x64；VS2022（仅构建 corpus 需要）、Rust 1.85+。
- `cargo build -p recraft-cli -p recraft-ui`；corpus 已构建（`corpus/build/x64/corpus.exe`，
  没有则演示脚本自动回退到 `notepad.exe`）。
- 演示脚本不会改动仓库：项目建在 `%TEMP%\recraft-demo-*`，结束时删除（`-Keep` 保留）。

## 一键演示

```powershell
# corpus 存在则用它，否则 notepad
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/demo.ps1
# 保留项目，接着开 GUI
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/demo.ps1 -Keep
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/demo.ps1 -PEFile C:\Windows\System32\notepad.exe
```

脚本依次展示（每步打印实际命令与输出，最后 `DEMO PASS`）：

| 步骤 | 展示点 |
|---|---|
| 1 PE headers | 架构、镜像基址、节表（`recraft-cli info`） |
| 2 import + analysis | 导入 → 函数/字符串/xref/API 标签，分析耗时 |
| 3 function discovery | 函数列表（corpus 31 个） |
| 4 structured pseudocode | `decompile --l2`：签名、参数名、结构（if/while） |
| 5 rename + prototype | 命令总线写入，`// prototype:` 与解析后的签名/参数名 |
| 6 struct layout + apply_type | `define-struct`/`apply-type` 后 `arg1->value` |
| 7 AI assistant | 真实样本（notepad）上 `ai ask`：模型自己调只读工具取证后作答 |
| 8 MCP | stdio JSON-RPC：`initialize` + `list_functions` 资源返回 |
| 9 metrics | 覆盖率/结构化成功率门禁指标 |

示例片段（corpus）：

```c
// prototype: int __stdcall demo_entry(const char* text, int count)
// L2 params: text=rcx, count=rdx
int32 __stdcall demo_entry(char* text, int32 count) {
    ...
}
```

AI 片段：

```text
$ recraft-cli ai ask demo.rcraft "哪些函数在操作注册表？"
  → find_api_callers {"api":"Reg"}
  → list_strings {"filter":"Software\\"}
  → function_summary {"addr":"0x140001fcc"}
答案：有三个函数在操作注册表……（工具调用轨迹在 stderr，答案在 stdout）
```

## GUI 走查（1–2 分钟）

1. 启动 `recraft.exe`，**File → Open/Import** 选择 `%TEMP%\recraft-demo-*\demo.rcraft`
   （用 `-Keep` 运行演示脚本会打印路径）。**File → Close project**（`Ctrl+W`）会卸载当前项目
   并回到欢迎页；正在跑的后台分析会被取消，布局/主题/语言/最近项目列表保持不变，之后可直接
   打开另一个项目。
2. 导入 PE 后**自动开始分析**（后台线程，可取消；与 IDA 加载即分析一致），需要重跑时走
   **Options → Analyze functions**（分析运行期间同一位置显示“分析中… Ns”与「取消」）。工作区
   按 IDA 布局组织：顶部**菜单栏**（File/Edit/Jump/Search/View/Options/Windows/Help，没有第二行
   工具栏）+ **全局导航带与图例**；左侧 **Functions**（按 IDA 的列：函数名 / 段 / 偏移 /
   长度 / 局部变量 / 参数 / 标志，带函数图标；点列标题排序，再点一次反向），其下方是 **Graph overview**（只在 Disassembly 的 Graph 模式出现，Text 模式把空间还给
   Functions，与 IDA 相同）；右侧**文档标签区**按固定顺序显示 **Disassembly、
   Decompile、Hex、Strings、Local Types、Imports、Exports、AI**（Names、Segments
   默认隐藏，可从 **Views** 菜单打开）；底部 **Output** 窗口；最下方为 **AU/状态栏**（地址、
   字节、函数、与 Hex 同步提示）。
   **Disassembly 是单个视图**，内部有 **Graph / Text 两种模式**：**空格键**或命令面板切换（菜单
   与快捷键都不再占一行工具栏），不会切换标签页；Graph 中双击基本块会切到 Text 并定位，
   **点击 Graph overview 里的块会在图内居中**（不离开 Graph）。图形按 IDA 的语义画：基本块按流层
   自上而下排布（同层兄弟并按前驱位置居中）、正交连线从块底边接到目标块顶边（回边绕右侧）、
   块大小随指令文本收缩，块内指令**全部列出、不截断**（长块就是一个高节点），被跳转到的块在块内
   首行写 `loc_…:`（只被顺序落入的块不写），当前行是灰底而不是描边；**双击一条连线会跳到它指向的
   目标块**（图内居中，不离开 Graph）；块可以拖动摆位（按函数分别记住，会话内切走再切回来位置还在，
   边会跟着块走）；图本身没有滚动条，**按住左键在空白处拖动可任意方向平移**（在块上按住则是移动块），
   滚轮上下平移、`Shift+滚轮`左右平移；缩放用 `Ctrl+滚轮`（以光标为中心）或状态条上的
   `Fit`/`-`/`+`（10–400%），“Fit”把整张图缩进面板；overview 把整张 CFG 缩放进面板，并用虚线框
   标出当前可视区域（图大于视口时）。空格同 IDA 只属于反汇编视图：Decompile 等
   页签里按空格没有作用；光标落在数据行或函数外时按空格会留在 Text 并在状态栏说明原因
   （IDA 的"该条目无法用图形显示"提示）。
   **Options → Theme** 或 `Ctrl+T` 可在**全浅色/全深色**主题间切换；默认是**全浅色**，
   选择随布局一起保存。
   ![Default light theme](images/ida-layout.png)
   ![Dark theme](images/ida-layout-dark.png)
   布局可拖动分屏/合并，自动保存到 `%LOCALAPPDATA%\ReCraft\gpui-state.json` 的 dock 树；
   「视图」菜单按种类打开/聚焦面板并带缩放项；「窗口」菜单动态列出当前真实打开的 dock 标签
   （当前窗口前打 ✓，点一下切过去），下面以分隔线接「重置布局」与「关闭当前面板」。
   两个词的分工见 [UI 设计基线 §6「视图与窗口」](UI.md)。
   快捷键：`F5` 反编译光标所在函数（IDA 同款，切到 Decompile 页签并把
   当前行居中）、**`Tab` 在反汇编与伪代码之间来回切换**（同 IDA：反汇编里按 `Tab` 等于 `F5`；
   伪代码里按 `Tab` 回到光标行对应的反汇编地址并保留该行高亮；切换不写导航历史，再按一次
   `Tab` 回到同一行且不会重新反编译）、`F2` Functions、`F3` Names、`F6` Imports、
   `F8` Segments、`F9` Hex、`F10` 开/关 AI 侧栏、`F11` Local Types；**`Shift+F12` 打开/聚焦 Strings**
    （同 IDA 的 Strings 窗口，页签关掉后按键会重新停靠）；Functions / Strings / Names / Imports /
    Exports / Segments / Xrefs 列表的**快速搜索默认只显示未激活的搜索框**（选中窗格或在列表里直接打字
    都不会开始过滤），**`Ctrl+F` 或鼠标点击搜索框**才激活输入并实时过滤、**`Esc` 清空过滤并退回列表**；
    每个列表窗口底部都有一条
   IDA 风格的 **`行 N / M`**（随行光标与过滤结果更新），点列标题排序；`X` 打开交叉引用对话框；`Space` 切换
   Disassembly 的 Graph/Text（仅反汇编视图；数据行上留在 Text 并提示）；**`Ctrl+=` /
   `Ctrl+-` / `Ctrl+0`** 缩放/重置代码视图字号
   （Text/Decompile/Hex）。分析没有独立快捷键（同 IDA）：导入时自动跑，重跑在菜单里。
   所有可配置命令也集中列在 `选项 → 快捷键…`（默认 `F1`）窗口里：点击按键录制新组合，
   `Esc` 取消、`Backspace`/`Delete` 清除，可单行或全部恢复默认；冲突会提示占用的动作，
   修改立即生效并保存到 `gpui-state.json`。
   **Strings** 采用 IDA 风格四列：**Address（段:地址）/ Length（hex）/ Type（C/C16）/
   String**；按数据库编码解码（UTF-16LE 不再乱码）、不再截断到 64 字节；单击选中并同步
   反汇编光标、双击跳到反汇编；可勾选隐藏 header/节名噪声，过滤框保留。双击字符串会
   在 Disassembly 中以数据行显示（`db '…',0` 或 `dw`，带 `; DATA XREF`），而不是把
   字节当指令反汇编；滚轮/PageUp/PageDown/上下键沿地址连续翻页——字面量是数据行，字面量
   之间的字节是原始 `db` 行，越过节边界继续翻，不会把填充字节当成指令解码。
   ![Strings view](images/strings.png)
   **Text 模式**操作数按语义分色：寄存器紫、立即数/地址青、符号名棕、字符串绿。
   ![Text mode operand colours](images/text-view.png)
   反汇编列表按 IDA 的 **IDA View** 排版：地址列是 `段名:16 位偏移`（`0000000140001424`，没有
   `0x`），指令列与注释列按 IDA 的 .lst 实测值排（`.text` 第 39/63 格、`.rdata` 第 40/64 格，
   即地址长度 + 17 与 + 24）；十六进制写成 IDA 的 `28h`/`0Ah`（0–9 仍用十进制），分支与全局
   访存直接写符号名（`call sub_140001678`、`jnz short loc_140001483`、`mov cs:byte_140023B40, 1`）
   而不是「地址 + 注释」；绝对内存操作数与 IDA 一样不带方括号——真正访存的写上段前缀
   （`mov cs:qword_140023B38`、`mov rax, gs:30h`），`lea` 只算地址所以只写名字
   （`lea rcx, aEnterFlag`；无类型时 `lea rax, unk_140024BD0`），只有寄存器相对的
   `[rsp+8]` 保留方括号。操作数指向字符串字面量时，字面量按 IDA 的写法贴在操作数后面
   （`lea rcx, aEnterFlag; "Enter flag: "`；超过 39 格截成 `"…"` 再补 `...`；低于
   Strings 面板最小长度的小字面量同样成项：`lea rdx, asc_140018448; "\r\n"`）。
   `; CODE XREF:` / `; DATA XREF:` 注释（带 `↑`/`↓` 与 `c` call、
   `j` jump、`o` offset、`r` read、`w` write 字母）；函数入口上方有 `public <名字>` 与
   `proc near`、`<名字>:` 标签行（都带地址），末尾有 `endp`。**字节列默认关闭**
   （`视图 → 显示字节` 打开，等价于 IDA 的 *Number of opcode bytes*），因此列表里不再有
   列标题条。`recraft-cli disasm` 输出**同一份列表**（行走进 `recraft-core`，GUI/CLI/MCP
   共用），`--count` 数的是行。
   数据区按项显示：字符串内联 `a<名字>`/`asc_<地址>` 并以转义字面量写出（`db '\r\n',0`），
   命名字符串上方有 `; const char <名字>[]` 类型注释；字符串之间的零填充合并成 `align <字节数>`；
   被 2/4/8/16 字节引用（含 `[table + index*scale]`）的数据项定型为 `dw`/`dd`/`dq`/`xmmword`
   （`xmmword_1400184c0 xmmword 0FFFF…h`、`off_1400184d0 dq offset sub_…`），其余未定义字节
   一字节一行 `db 0`。被引用的未定义字节拿 `unk_<地址>` 名并带 `; const char unk_…[]` 类型
   注释，可打印字节后面还有字符注释（`unk_1400183c0 db  3Dh ; =`）。
   注：拖出的 tab 目前是**应用内浮动窗口**，不是独立 OS 窗口（评估与后续计划见
   [ADR-012](adr/ADR-012-multi-window.md)）。
3. 点击函数（或按 **`F5`**）→ 中间 **Decompile** 页签，直接显示结构化反编译与签名（没有 L0/L1/L2 开关）；**Disassembly**
   的 **Graph** 模式看 CFG。`F5` 会把光标所在函数的伪代码居中显示（同 IDA 的反编译键）；
   在伪代码里按 **`Tab`** 回到该行对应的反汇编（Graph 模式下回到同一张图）。
   反编译与反汇编**联动**：反汇编行有 IDA 式整行高亮（点击任意位置选中、双击/`Enter` 跟随、
   右键菜单、
   Jump 菜单里的后退/前进、顶部导航带可点击跳转）；反汇编选中行在反编译里同步高亮，
   反编译**单击**同步光标；**双击函数名进入该函数**（Jump → Back 返回调用方），**双击字符串字面量跳到该字符串的数据**（`db '…',0`），双击其他位置跳到反汇编。
   伪代码按 C 语法分色（深/浅主题各自映射）：关键字与类型名蓝、寄存器紫、函数/标签/全局名金、
   数字用立即数色、字符串与注释绿；局部变量与标点保持正文色。
   ![Decompile view](images/decompile.png)
4. 底部 **Hex** 面板跟随选中地址（可切 Bytes/Words、点击选字节、双击跳转、Follow
   selection 回到当前函数）；**Enter/双击地址**跟随操作数目标，`Esc` 回退。
    **数据/类型操作**：反汇编行按 `C`（代码）/`D`（数据）/`A`（字符串数据）/`U`（取消定义）/
    `P`（建函数），或右键菜单选择。`U` 是 IDA 的 Undefine：把光标所在**完整项**（整条指令、
    整个数据项或含终止符的字符串）变成逐字节未定义 `db`；先拖选或 Shift 选择多行时转换整个选区。
    目前只转换当前项/选区，不模拟 IDA 对后续无引用指令的连带清理。
    字符串项同时从 Strings 窗口消失，但函数记录、名字和注释保留（“取消函数”是另一条命令，
    不再占用 `U`）。右键与 `Ctrl+P` 的“取消定义”和 `U` 走同一实现；一次 `Ctrl+Z` 同时恢复
    字节分类与字符串，一次 `Ctrl+Y` 完整重做。`C` 让数据段里的地址也反汇编，`D` 变成纯字节。
    **`A`（IDA 的 MakeStrlit）** 把 `U` 之后的未定义字节建成 NUL 收尾的 ASCII C 字符串项
    （重新分析不会丢）：无多行选区时从光标起自动读到第一个 NUL；按住 Shift 或拖动选中多行
    时以选区为范围，NUL 应在选区末尾或紧随其后。已有可见字符串只提示不改，被隐藏的字符串
    则恢复并保留文本覆盖；目标是代码/数据、与已有字符串（包括被 `U` 隐藏的）重叠或选区没有
    合法 NUL 边界时只提示不改写。旧式“直接覆盖任意字节”的行为已按 IDA 语义收紧，需先 `U`。
    字符串定义与字节分类同批，一次 `Ctrl+Z` / `Ctrl+Y` 成对往返。`A` 默认只建 ASCII C 串；
    UTF-16LE、`Alt+A` 风格设置及 `Array` 改长度是独立功能，不混进裸 `A`。
    这些操作与随附的删除写进同一命令批次，一次 `Ctrl+Z` 撤回。**右键 → Structures…** 打开结构体窗口，可定义
   `0:tag:u32, 16:value:i32` 布局并绑定到当前函数参数槽；右键 **Edit prototype…** 编辑函数原型。
   左侧 **Functions** 有过滤框（名字/地址）。**所有列表窗口（Functions / Strings / Imports /
   Exports / Names / Segments）都按 IDA 的行光标规则工作**：单击行内任意位置只移动高亮、代码视图
   留在原处，**双击或回车**才在反汇编里打开该行；列表获得焦点时 **↑/↓/Home/End** 移动行光标、
   **PageUp/PageDown 按面板当时可见的行数翻页**（选中行自动滚入视野），焦点在代码视图时这些键
   仍归代码视图。**右键**任意一行弹出
   IDA 式行菜单：**跳转到 / 反编译该函数**（仅 Functions）/ **改名… / 交叉引用 / 复制该行 /
    复制地址**，命令作用于右键那一行（行光标随之移动），不影响反汇编光标。**Functions 的列宽固定**
    （函数名 / 段 / 偏移 / 长度，函数名列按 IDA 实机的 257px），不会为了塞下后面的列而先挤掉函数名：
    面板变窄时先裁掉右侧列，左侧函数名保持可见；底部有独立的横向滚动条（也支持 Shift+滚轮），
    列标题跟着行一起横滚，滚到右侧即可查看偏移与长度。
   **Decompile** 行点击
   反跳反汇编；**`X`** 弹出 IDA 风格的
   **`xrefs to …` 对话框**（标题为 `交叉引用 <名字>`；光标下是函数名、全局量、字符串字面量、局部变量，
   以及写成 `0x…` 的地址），列出**引用进来**的行；**`Ctrl+J`**（或反汇编右键「引用出去（从该地址）」）
   另开 **`xrefs from …`** 窗口（标题为 `引用出去 <地址>`），只列该地址**自己发出**的引用。两个窗口
   四列相同：**Direction（另一端相对**光标所在处**：地址更低 = `Up`、更高 = `Down`，与反汇编行尾 ↑/↓
   同一套约定；所以反编译视图里在靠后的语句上查一个函数名，前面的调用点读 `Up`、后面的读 `Down`，同一
   窗口里 Up/Down 混排是正常的）、Type（`p` call、`j` jump、`o` offset、`r` read、
   `w` write）、Address（`main:loc_1400010b9`）、Text（另一端指令，`to` 窗口里字符串以 `; 'flag{…}'`
   附在行尾）**；单击选中、双击或 `OK`/Enter 跟随并关闭、`Cancel`/Esc 关闭，`Search` 过滤，`Help` 显示
   类型图例。`to` 窗口行首的箭头标出**光标处的那条引用**（反编译视图里是光标所在语句发出的引用，
   反汇编里是光标那条
   指令发出的引用），打开时行光标就落在这行，它的方向列写 **`当前`**（其余行写 `向上`/`向下`）。
   反汇编里 **`Ctrl+J`** 打开的「引用出去」窗口同样每行写 `当前`（那些行就是光标这条指令发出的引用）。
5. 左侧 **AI** 侧栏只有一个入口：**分析助手**。直接提问（例如“哪些函数在操作注册表？”），
   模型自己调只读工具取证后作答，工具调用轨迹可展开核对；选中伪代码/字节后还可以「附带
   选中内容」追问。工具栏「设置」、状态行或 **选项 → AI 设置…** 打开独立的 AI 设置窗口：
   可选 DeepSeek / OpenCode Go / 自定义端点，配模型、密钥（显示/隐藏、复制、清除）和最大
   token，也可编辑中英文系统提示词（保存在 `%LOCALAPPDATA%\ReCraft\ai-settings.json`）。
   助手只读：它给出的改名建议是正文里的文字，要改库仍按 `N`（或走 MCP 写工具）。
6. **Strings/Imports** 页签与 **`X`** 交叉引用对话框展示引用与 API 分类；**Exports** 页签在导出表之后
   列出模块自身的入口点——EXE 读作 `start`、DLL 读作 `DllEntryPoint`（和 IDA 的 entry points
   窗口一致，入口点排在最后一行；用户改名后这里跟着变）。UI 支持 EN/zh-CN 切换。

## 对接 MCP 客户端

OpenCode 作客户端（自己拉起 `serve-mcp`，一次配置后用 `open_program` 直接打开程序；默认不
限制可访问目录，只需服务器进程有权访问）：

```powershell
opencode mcp add recraft -- C:\path\to\recraft-cli.exe serve-mcp
# 需要目录白名单（只允许 C:\samples 与用户项目目录）时加 --allow-dir：
opencode mcp add recraft -- C:\path\to\recraft-cli.exe serve-mcp --allow-dir C:\samples
# 需要只读模式时加 --read-only（默认已允许写工具）：
opencode mcp add recraft -- C:\path\to\recraft-cli.exe serve-mcp --read-only
```

等价的 `opencode.json`：

```json
{
  "mcp": {
    "servers": {
      "recraft": {
        "type": "local",
        "command": ["C:\\path\\to\\recraft-cli.exe", "serve-mcp"]
      }
    }
  }
}
```

想固定演示项目时，把项目路径加在 `serve-mcp` 后面（`serve-mcp C:\\path\\to\\project.rcraft`）；
空注册表仍是推荐形态。

客户端可获得 `list_functions`、`get_disassembly`、`get_pseudocode`、`xrefs_*`、
`list_strings`、`list_imports`、`list_exports`、`get_metadata`、`callgraph`、
`search_bytes`、`function_summary`、`find_api_callers`，以及
`recraft://project/{id}/functions|strings|imports|pseudocode/{func}` 资源；默认还会注册
`rename`/`set_comment`/`set_prototype`/`apply_type`/`define_function`/`define_struct`/`batch`/`undo`
写工具，传 `--read-only` 后仅注册读工具。

## 本地 LLM（可选）

```powershell
# 本机 Ollama（默认离线，显式开启才联网）
$env:RECRAFT_AI_PROVIDER = 'ollama'
$env:RECRAFT_AI_ENDPOINT = 'http://127.0.0.1:11434'
$env:RECRAFT_AI_MODEL = 'qwen2.5-coder'
$env:RECRAFT_AI_API_KEY = 'local'      # Ollama 不校验，但启用条件要求存在
recraft-cli ai provider                     # state=enabled
recraft-cli ai ask demo.rcraft "main 做了什么？"
```

## 演示话术（对外 10 分钟）

1. **问题**（1 min）：闭源 IDA 昂贵/不可定制；ReCraft 是 AGPL-3.0-only 的原生 Rust 工具。
2. **导入与分析**（2 min）：1 GiB 样本门禁（zip 体积、内存 ≤512 MiB）、函数发现、API 分类。
3. **反编译**（3 min）：L2 结构化、字段/数组/结构体/原型、golden 回归与质量门禁。
4. **AI 与写回**（2 min）：Proposal 带证据与置信度；只有人工确认才经命令总线写入，可 undo。
5. **生态**（1 min）：MCP 让 OpenCode 等直接查询项目；纯本地、无云端依赖。
6. **路线**（1 min）：M4 公开预览 → 动态调试（后续版本）。

## 排障

- `demo assertion failed`：通常是 corpus 未构建或不是 x64；重建 `corpus/build.ps1`。
- 中文乱码：用 Windows Terminal / PowerShell 7；本仓库脚本为 ASCII 输出。
- AI 无建议：样本没有 API 导入/字符串引用时启发式不会提案（corpus 就是这种情形），
  演示脚本因此自动改用 notepad 演示 AI。
