//! Wayland `zwp_idle_inhibit_manager_v1` 防休眠控制器。
//!
//! - 默认关闭（`idle_inhibit_enabled = false`），以免异常阻断用户的 `hypridle` 息屏/锁屏策略；
//! - 当用户开启该开关后，严格仅在活跃播放（`PlaybackState::Playing`）期间持有 `zwp_idle_inhibitor_v1`，
//!   暂停、停止、错误、关闭开关或窗口关闭时立即 `destroy()` 并刷新连接。

use gdk4_wayland::{WaylandDisplay, WaylandSurface, prelude::WaylandSurfaceExtManual};
use gtk4::prelude::*;
use tracing::{debug, info, warn};
use wayland_client::protocol::{wl_registry, wl_surface::WlSurface};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols::wp::idle_inhibit::zv1::client::{
    zwp_idle_inhibit_manager_v1::ZwpIdleInhibitManagerV1, zwp_idle_inhibitor_v1::ZwpIdleInhibitorV1,
};

/// 确定性防休眠策略判定（与具体 Wayland 显示对象解耦以便单测验证）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IdleInhibitPolicy {
    pub enabled: bool,
    pub is_playing: bool,
}

impl IdleInhibitPolicy {
    pub fn should_inhibit(self) -> bool {
        self.enabled && self.is_playing
    }
}

struct WaylandIdleState {
    manager: Option<ZwpIdleInhibitManagerV1>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for WaylandIdleState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == ZwpIdleInhibitManagerV1::interface().name
            && state.manager.is_none()
        {
            let mgr = registry.bind::<ZwpIdleInhibitManagerV1, _, _>(name, version.min(1), qh, ());
            state.manager = Some(mgr);
        }
    }
}

impl Dispatch<ZwpIdleInhibitManagerV1, ()> for WaylandIdleState {
    fn event(
        _: &mut Self,
        _: &ZwpIdleInhibitManagerV1,
        _: <ZwpIdleInhibitManagerV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpIdleInhibitorV1, ()> for WaylandIdleState {
    fn event(
        _: &mut Self,
        _: &ZwpIdleInhibitorV1,
        _: <ZwpIdleInhibitorV1 as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

struct WaylandBackend {
    conn: Connection,
    _queue: EventQueue<WaylandIdleState>,
    qh: QueueHandle<WaylandIdleState>,
    manager: ZwpIdleInhibitManagerV1,
    surface: WlSurface,
}

/// 窗口级 Wayland `zwp_idle_inhibit_manager_v1` 防休眠句柄（必须在 GTK 主线程使用）。
#[derive(Default)]
pub struct WaylandIdleInhibitor {
    policy: IdleInhibitPolicy,
    backend: Option<WaylandBackend>,
    unavailable: bool,
    active_inhibitor: Option<ZwpIdleInhibitorV1>,
}

impl WaylandIdleInhibitor {
    pub fn new(enabled: bool) -> Self {
        Self {
            policy: IdleInhibitPolicy {
                enabled,
                is_playing: false,
            },
            backend: None,
            unavailable: false,
            active_inhibitor: None,
        }
    }

    pub fn set_enabled(&mut self, window: &impl IsA<gtk4::Widget>, enabled: bool) {
        self.policy.enabled = enabled;
        self.reconcile(window);
    }

    pub fn set_playing(&mut self, window: &impl IsA<gtk4::Widget>, is_playing: bool) {
        self.policy.is_playing = is_playing;
        self.reconcile(window);
    }

    /// 立即销毁并释放当前抑制器（暂停/停播/关闭窗口时调用）。
    pub fn release(&mut self) {
        if let Some(inhibitor) = self.active_inhibitor.take() {
            inhibitor.destroy();
            if let Some(backend) = &self.backend {
                let _ = backend.conn.flush();
            }
            debug!("Released Wayland zwp_idle_inhibitor_v1");
        }
    }

    pub fn reconcile(&mut self, window: &impl IsA<gtk4::Widget>) {
        if !self.policy.should_inhibit() {
            self.release();
            return;
        }
        if self.active_inhibitor.is_some() || self.unavailable {
            return;
        }

        if self.backend.is_none() {
            match init_wayland_backend(window) {
                Ok(Some(b)) => {
                    self.backend = Some(b);
                }
                Ok(None) => {
                    // Surface 尚未映射或非 Wayland 显示后端；等待下次状态/map 时重试
                    return;
                }
                Err(reason) => {
                    warn!(reason = %reason, "Wayland zwp_idle_inhibit_manager_v1 不可用");
                    self.unavailable = true;
                    return;
                }
            }
        }

        if let Some(backend) = &self.backend {
            let inhibitor = backend
                .manager
                .create_inhibitor(&backend.surface, &backend.qh, ());
            let _ = backend.conn.flush();
            self.active_inhibitor = Some(inhibitor);
            debug!("Acquired Wayland zwp_idle_inhibitor_v1 for active playback");
        }
    }
}

impl Drop for WaylandIdleInhibitor {
    fn drop(&mut self) {
        self.release();
    }
}

fn init_wayland_backend(window: &impl IsA<gtk4::Widget>) -> Result<Option<WaylandBackend>, String> {
    let Some(native) = window.as_ref().native() else {
        return Ok(None);
    };
    let Some(surface) = native.surface() else {
        return Ok(None);
    };
    let Ok(wl_gdk_surface) = surface.downcast::<WaylandSurface>() else {
        return Err("当前非 Wayland 图形会话".to_string());
    };
    let Ok(wl_gdk_display) = wl_gdk_surface.display().downcast::<WaylandDisplay>() else {
        return Err("无法获取 GDK WaylandDisplay".to_string());
    };
    let Some(wl_display) = wl_gdk_display.wl_display() else {
        return Err("wl_display 代理为空".to_string());
    };
    let Some(wl_surface) = wl_gdk_surface.wl_surface() else {
        return Ok(None);
    };
    let Some(backend) = wl_display.backend().upgrade() else {
        return Err("Wayland 后端连接已释放".to_string());
    };

    // 复用 GDK 共享 Connection 创建独立私有 EventQueue，绝不抢占 GTK 主线程默认队列
    let conn = Connection::from_backend(backend);

    let mut queue: EventQueue<WaylandIdleState> = conn.new_event_queue();
    let qh = queue.handle();
    let mut state = WaylandIdleState { manager: None };
    let _registry = wl_display.get_registry(&qh, ());
    queue
        .roundtrip(&mut state)
        .map_err(|e| format!("Wayland registry roundtrip 失败: {e}"))?;

    let Some(manager) = state.manager else {
        return Err("合成器未广播 zwp_idle_inhibit_manager_v1 全局扩展".to_string());
    };

    info!("Bound Wayland zwp_idle_inhibit_manager_v1");
    Ok(Some(WaylandBackend {
        conn,
        _queue: queue,
        qh,
        manager,
        surface: wl_surface,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_inhibits_only_when_enabled_and_actively_playing() {
        let mut p = IdleInhibitPolicy::default();
        assert!(!p.enabled);
        assert!(!p.should_inhibit());

        // 开关关闭时，即使播放也不阻断 hypridle
        p.is_playing = true;
        assert!(!p.should_inhibit());

        // 开启且播放中才持锁
        p.enabled = true;
        assert!(p.should_inhibit());

        // 暂停或关闭开关立刻释放
        p.is_playing = false;
        assert!(!p.should_inhibit());

        p.is_playing = true;
        p.enabled = false;
        assert!(!p.should_inhibit());
    }
}
