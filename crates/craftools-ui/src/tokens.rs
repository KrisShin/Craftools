//! 与主题无关的几何、间距与动效常量（与 app `glass.rs::tokens` 保持同值）。

/// 主窗口圆角（逻辑像素）。
pub const RADIUS_WINDOW: f32 = 16.0;
/// 次级面板/卡片圆角。
pub const RADIUS_PANEL: f32 = 14.0;
/// 卡片内部子块圆角。
pub const RADIUS_CARD: f32 = 12.0;
/// 按钮、输入框等控件圆角。
pub const RADIUS_CONTROL: f32 = 10.0;
/// 小尺寸图标按钮/键帽圆角。
pub const RADIUS_SMALL: f32 = 8.0;

pub const SPACE_XS: f32 = 4.0;
pub const SPACE_SM: f32 = 8.0;
pub const SPACE_MD: f32 = 12.0;
pub const SPACE_LG: f32 = 16.0;
pub const SPACE_XL: f32 = 24.0;

/// 悬停/按压等高频率反馈时长（秒）。
pub const MOTION_FAST: f32 = 0.12;
/// 选中、焦点、页面切换时长（秒）。
pub const MOTION_BASE: f32 = 0.18;
/// 窗口/浮层出现消失时长（秒）。
pub const MOTION_SLOW: f32 = 0.28;
