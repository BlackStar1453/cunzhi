//! 寄存（ADR-0004）：终端里 `/stash` 登记的交接，在托盘「寄存（N）…」里查看、一键开新终端接着做。
pub mod store;
#[cfg(unix)]
pub mod host;
