# Rift 的 VT100 补丁

这里保留了 [vt100 0.18.1](https://crates.io/crates/vt100/0.18.1) 源码、原始 Cargo.toml、[MIT 许可](LICENSE)及上游说明。发布包 SHA-256 为 `eb05cdd19ae8707bf6a0a269972c07e6358103a7079faec749dec318a5b3dc23`。工作区通过根目录 Cargo.toml 的 `[patch.crates-io]` 使用这个版本，无需修改开发机上的 Cargo 缓存。

上游在列数变化时直接截断主屏每行内容，增减宽度都会重置折行标记。应用从屏幕识别路径时已经无法恢复这些内容。补丁保留了上游的 VT 解析、输入模式和历史容量限制。

- `src/grid/reflow.rs` 在主屏列数变化时按软换行合并单元格，根据新宽度重新排版，跟踪光标、保存的光标和历史视口。
- `src/grid.rs` 选择主屏重排或备用屏幕的固定网格。仅改变高度时沿用上游算法。
- `src/row.rs` 保留历史行恢复空白填充时的软换行标记。
- `src/screen.rs` 区分双宽字符在行末剩一格时的自动换行和显式换行。
- `src/grid.rs` 和 `src/screen.rs` 提供当前屏幕的起始行号与只读历史行，供跨屏选取文字时定位和复制。读取不会移动视口。
- `src/screen.rs` 记录主屏最近一次启用括号粘贴时的光标位置，供终端判断多行编辑边界。重排时随原有字符重新定位，退出模式、切换备用屏或清屏时丢弃该位置。
- `src/parser.rs` 更新了对应的尺寸变更说明。

升级时核对上述修改。上游提供等价行为后可以移除补丁并重新锁定依赖。验证使用 `cargo test -p rift-terminal --test reflow`、`cargo test -p rift-app --lib terminal_` 和 `cargo test -p rift-app --test file_workspace`。
