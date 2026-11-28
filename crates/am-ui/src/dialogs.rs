//! 对话框占位模块（M2a Track B 实现 Cookie 导入、Wrapper 2FA、偏移校准与 Hi-Res 配置弹窗）。

/// 预留的 UI 交互弹窗类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogKind {
    CookieImport,
    WrapperTwoFactor,
    OffsetCalibration,
    HiresConfigGuide,
}
