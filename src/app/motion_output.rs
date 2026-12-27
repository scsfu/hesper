//! GDK 未公开输出 ColorState 时，通过只读的 Wayland 输出描述查询实际传递函数。
//! 在阻塞工作线程使用独立连接，绝不修改 GTK surface 或合成器的色彩配置。

use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop,
    protocol::{wl_output, wl_registry},
};
use wayland_protocols::wp::color_management::v1::client::{
    wp_color_management_output_v1::WpColorManagementOutputV1,
    wp_color_manager_v1::{TransferFunction, WpColorManagerV1},
    wp_image_description_info_v1 as info, wp_image_description_v1 as description,
};

#[derive(Default)]
struct Probe {
    manager: Option<WpColorManagerV1>,
    connector: String,
    output: Option<wl_output::WlOutput>,
    hdr: Option<bool>,
}

pub(super) fn output_is_hdr(connector: &str) -> Option<bool> {
    let connection = Connection::connect_to_env().ok()?;
    let mut queue = connection.new_event_queue::<Probe>();
    let handle = queue.handle();
    let mut state = Probe {
        connector: connector.to_owned(),
        ..Default::default()
    };
    connection.display().get_registry(&handle, ());
    queue.roundtrip(&mut state).ok()?;
    let manager = state.manager.take()?;
    // wl_output.name 在绑定输出后的第二轮到达。
    queue.roundtrip(&mut state).ok()?;
    let output = manager.get_output(state.output.as_ref()?, &handle, ());
    let _description = output.get_image_description(&handle, ());
    queue.roundtrip(&mut state).ok()?;
    queue.roundtrip(&mut state).ok()?;
    state.hdr
}

impl Dispatch<wl_registry::WlRegistry, ()> for Probe {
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
        {
            if interface == WpColorManagerV1::interface().name {
                state.manager = Some(registry.bind(name, 1, qh, ()));
            } else if interface == wl_output::WlOutput::interface().name && version >= 4 {
                registry.bind::<wl_output::WlOutput, _, _>(name, 4, qh, ());
            }
        }
    }
}

impl Dispatch<wl_output::WlOutput, ()> for Probe {
    fn event(
        state: &mut Self,
        output: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event
            && name == state.connector
        {
            state.output = Some(output.clone());
        }
    }
}

delegate_noop!(Probe: ignore WpColorManagerV1);
delegate_noop!(Probe: ignore WpColorManagementOutputV1);

impl Dispatch<description::WpImageDescriptionV1, ()> for Probe {
    fn event(
        _: &mut Self,
        image: &description::WpImageDescriptionV1,
        event: description::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let description::Event::Ready { .. } = event {
            image.get_information(qh, ());
        }
    }
}

impl Dispatch<info::WpImageDescriptionInfoV1, ()> for Probe {
    fn event(
        state: &mut Self,
        _: &info::WpImageDescriptionInfoV1,
        event: info::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let info::Event::TfNamed {
            tf: WEnum::Value(tf),
        } = event
        {
            state.hdr = Some(matches!(
                tf,
                TransferFunction::St2084Pq | TransferFunction::Hlg
            ));
        }
    }
}
