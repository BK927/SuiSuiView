use std::sync::mpsc;
use std::time::{Duration, Instant};

use egui_wgpu::wgpu;

use super::elapsed_ms;

pub(in crate::app) struct PrewarmedWgpu {
    pub(in crate::app) instance: wgpu::Instance,
    pub(in crate::app) adapter: wgpu::Adapter,
    pub(in crate::app) device: wgpu::Device,
    pub(in crate::app) queue: wgpu::Queue,
}

pub(in crate::app) struct PrewarmReport {
    pub(in crate::app) ready_ms: f64,
    pub(in crate::app) init_ms: f64,
    pub(in crate::app) adapter_name: Option<String>,
    pub(in crate::app) backend: Option<String>,
    pub(in crate::app) device_type: Option<String>,
    pub(in crate::app) result: Result<PrewarmedWgpu, String>,
}

pub(in crate::app) fn run_wgpu_prewarm(started_at: Instant) -> PrewarmReport {
    pollster::block_on(run_wgpu_prewarm_async(started_at))
}

pub(in crate::app) fn recv_prewarm_report(
    receiver: &mpsc::Receiver<PrewarmReport>,
    timeout: Duration,
) -> Result<PrewarmReport, String> {
    match receiver.recv_timeout(timeout) {
        Ok(report) => Ok(report),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(format!(
            "WGPU prewarm timed out after {:.1} seconds",
            timeout.as_secs_f64()
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err("WGPU prewarm thread disconnected before reporting a result".to_owned())
        }
    }
}

async fn run_wgpu_prewarm_async(started_at: Instant) -> PrewarmReport {
    let init_started = Instant::now();
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::from_env().unwrap_or(wgpu::Backends::PRIMARY),
        flags: wgpu::InstanceFlags::empty().with_env(),
        backend_options: wgpu::BackendOptions::from_env_or_default(),
    });
    let adapter = match instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: None,
        })
        .await
    {
        Ok(adapter) => adapter,
        Err(error) => {
            return PrewarmReport {
                ready_ms: elapsed_ms(started_at.elapsed()),
                init_ms: elapsed_ms(init_started.elapsed()),
                adapter_name: None,
                backend: None,
                device_type: None,
                result: Err(format!("request_adapter failed: {error}")),
            };
        }
    };

    let info = adapter.get_info();
    let device_queue = adapter
        .request_device(&wgpu::DeviceDescriptor {
            label: Some("suisuiview-app-handoff-prewarm-device"),
            required_features: wgpu::Features::default(),
            required_limits: wgpu::Limits {
                // Tall pages and 2x SR outputs exceed WebGPU's 8192 default;
                // desktop GPUs usually allow 16384 or more. Keep 8192 as the
                // floor so weaker adapters still fall back to Glow as before.
                max_texture_dimension_2d: adapter.limits().max_texture_dimension_2d.max(8192),
                ..wgpu::Limits::default()
            },
            // The default `Performance` hint reserves large allocator blocks:
            // on Vulkan it cost about 100 MB of private working set over
            // `MemoryUsage`, with no measurable page-turn latency difference.
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            trace: wgpu::Trace::Off,
        })
        .await;
    let (device, queue) = match device_queue {
        Ok(value) => {
            // wgpu's default handler panics, which would close the viewer over
            // one bad draw. Report it and keep running instead.
            value.0.on_uncaptured_error(Box::new(|error| {
                eprintln!("SuiSuiView GPU validation error: {error}");
            }));
            value
        }
        Err(error) => {
            return PrewarmReport {
                ready_ms: elapsed_ms(started_at.elapsed()),
                init_ms: elapsed_ms(init_started.elapsed()),
                adapter_name: Some(info.name),
                backend: Some(info.backend.to_str().to_owned()),
                device_type: Some(device_type_label(info.device_type).to_owned()),
                result: Err(format!("request_device failed: {error}")),
            };
        }
    };

    PrewarmReport {
        ready_ms: elapsed_ms(started_at.elapsed()),
        init_ms: elapsed_ms(init_started.elapsed()),
        adapter_name: Some(info.name),
        backend: Some(info.backend.to_str().to_owned()),
        device_type: Some(device_type_label(info.device_type).to_owned()),
        result: Ok(PrewarmedWgpu {
            instance,
            adapter,
            device,
            queue,
        }),
    }
}

fn device_type_label(device_type: wgpu::DeviceType) -> &'static str {
    match device_type {
        wgpu::DeviceType::Other => "other",
        wgpu::DeviceType::IntegratedGpu => "integrated",
        wgpu::DeviceType::DiscreteGpu => "discrete",
        wgpu::DeviceType::VirtualGpu => "virtual",
        wgpu::DeviceType::Cpu => "cpu",
    }
}

#[cfg(test)]
mod tests {
    use super::{recv_prewarm_report, PrewarmReport};
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn wait_for_report_has_a_bounded_timeout() {
        let (_sender, receiver) = mpsc::channel();
        let Err(error) = recv_prewarm_report(&receiver, Duration::ZERO) else {
            panic!("an empty channel must time out");
        };
        assert!(error.contains("timed out"));
    }

    #[test]
    fn wait_for_report_distinguishes_worker_disconnect() {
        let (sender, receiver) = mpsc::channel::<PrewarmReport>();
        drop(sender);
        let Err(error) = recv_prewarm_report(&receiver, Duration::from_secs(1)) else {
            panic!("a disconnected channel must report an error");
        };
        assert!(error.contains("disconnected"));
    }

    #[test]
    fn worker_failure_report_is_delivered_for_explicit_fallback() {
        let (sender, receiver) = mpsc::channel();
        sender
            .send(PrewarmReport {
                ready_ms: 1.0,
                init_ms: 1.0,
                adapter_name: None,
                backend: None,
                device_type: None,
                result: Err("synthetic adapter failure".to_owned()),
            })
            .unwrap();

        let report = recv_prewarm_report(&receiver, Duration::from_secs(1)).unwrap();
        assert!(matches!(
            report.result,
            Err(ref error) if error == "synthetic adapter failure"
        ));
    }
}
