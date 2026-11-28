//! 240Hz 歌词布局预算与弹簧阻尼自管滚动骨架（M2a Track A 实现物理插值）。

/// 240Hz 显示器硬帧时间预算（2560x1600@240Hz, vrr=false）。
pub const TARGET_FRAME_BUDGET_MS: f64 = 4.167;

/// 单帧绘制目标耗时上限（为合成器留出安全余量）。
pub const TARGET_RENDER_MS: f64 = 2.5;

/// 连续帧超时降级门槛（关闭非聚焦行 `push_blur` 景深）。
pub const BLUR_DOWNGRADE_THRESHOLD_MS: f64 = 3.5;

/// 弹簧阻尼自管滚动状态（M2 骨架占位）。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SpringScrollState {
    pub scroll_y: f64,
    pub target_y: f64,
    pub velocity_y: f64,
}

impl SpringScrollState {
    /// 滚动位置与速度是否均已收敛到静止阈值以内。
    pub fn is_settled(&self) -> bool {
        (self.target_y - self.scroll_y).abs() < 0.25 && self.velocity_y.abs() < 0.5
    }
}
