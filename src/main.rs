#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod board;
mod camera;
mod capture;
mod code;
mod codec;
mod config;
mod firewall;
mod firma;
mod gpu;
mod group;
mod guard;
mod install;
mod keys;
mod links;
mod net;
mod pace;
mod photo;
mod quality;
mod steady;
mod stream;
mod title;
mod ui;
mod update;

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use egui_winit::accesskit_winit;
use windows::{
    Win32::{
        Foundation::HWND,
        Graphics::{
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
    },
    core::Interface,
};
use winit::{
    application::ApplicationHandler,
    dpi::LogicalSize,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    platform::windows::{CornerPreference, IconExtWindows, WindowAttributesExtWindows},
    window::{Fullscreen, Icon, Window, WindowId},
};

use gpu::{Gpu, SharedId, Size};
use stream::Feed;
use ui::Quit;

pub enum Wake {
    /// Algo cambió en la red o en el audio y hay que volver a dibujar.
    Changed,
    Accessibility(accesskit_winit::Event),
}

impl From<accesskit_winit::Event> for Wake {
    fn from(event: accesskit_winit::Event) -> Self {
        Wake::Accessibility(event)
    }
}

fn main() -> Result<()> {
    let option = std::env::args().nth(1);
    match option.as_deref() {
        Some(guard::APP) => {
            guard::log_panics();
            run().inspect_err(fail)
        }
        Some(install::UNINSTALL) => install::uninstall(),
        None if guard::already_open() => Ok(()),
        other => guard::supervise(other == Some(guard::UPDATED)),
    }
}

/// Termina sin despedirse de la sala, para que el guardián vuelva a ella. Tampoco espera a los
/// hilos de audio y video, que podrían estar trabados por la misma falla.
fn fail(e: &anyhow::Error) {
    guard::log(&format!("{e:#}"));
    std::process::exit(guard::FAILED);
}

fn run() -> Result<()> {
    guard::announce();
    guard::raise_priority();
    // Para listar los dispositivos de sonido; las ventanas exigen este modo.
    wasapi::initialize_sta().ok()?;
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    let events = EventLoop::<Wake>::with_user_event().build()?;
    let proxy = events.create_proxy();
    let wake = proxy.clone();
    let app = ui::App::new(
        runtime.handle().clone(),
        std::sync::Arc::new(move || {
            let _ = wake.send_event(Wake::Changed);
        }),
    );
    let mut host = Host { app, proxy, window: None, gfx: None, failing: None, error: None };
    events.run_app(&mut host)?;
    if let Some(e) = &host.error {
        fail(e);
    }
    host.app.shutdown();
    Ok(())
}

struct Host {
    app: ui::App,
    proxy: EventLoopProxy<Wake>,
    // Antes que la ventana, para que se libere primero.
    gfx: Option<Gfx>,
    window: Option<Window>,
    /// Desde cuándo no se logra dibujar.
    failing: Option<Instant>,
    error: Option<anyhow::Error>,
}

impl Host {
    fn open(&mut self, event_loop: &ActiveEventLoop) -> Result<()> {
        // Oculta hasta tener lista la accesibilidad, que lo exige así.
        let attributes = Window::default_attributes()
            .with_title("Parlanda")
            .with_window_icon(Icon::from_resource(1, None).ok())
            .with_inner_size(LogicalSize::new(960.0, 640.0))
            .with_min_inner_size(LogicalSize::new(720.0, 480.0))
            .with_decorations(false)
            .with_undecorated_shadow(true)
            .with_corner_preference(CornerPreference::Round)
            .with_visible(false);
        let window = event_loop.create_window(attributes)?;
        if let Ok(RawWindowHandle::Win32(handle)) = window.window_handle().map(|h| h.as_raw()) {
            title::attach(HWND(handle.hwnd.get() as _));
        }
        self.gfx = Some(Gfx::new(&window, event_loop, &self.proxy)?);
        window.set_visible(true);
        window.request_redraw();
        self.window = Some(window);
        Ok(())
    }

    fn draw(&mut self, event_loop: &ActiveEventLoop) -> Result<()> {
        let (Some(window), Some(gfx)) = (&self.window, &mut self.gfx) else { return Ok(()) };
        let size = window.inner_size();
        if size.width == 0 || size.height == 0 {
            return Ok(()); // Minimizada: no se gasta GPU.
        }
        let Err(e) = gfx.draw(window, &mut self.app, event_loop) else {
            self.failing = None;
            return Ok(());
        };
        // El driver se reinició o cambió la GPU: se rehace todo sobre la misma ventana.
        eprintln!("[video] se perdió la GPU, reintentando: {e}");
        if self.failing.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(5) {
            return Err(e.context("la GPU no se recupera"));
        }
        std::thread::sleep(Duration::from_millis(100));
        self.gfx = None;
        self.gfx = Some(Gfx::new(window, event_loop, &self.proxy)?);
        window.request_redraw();
        Ok(())
    }

    fn check(&mut self, event_loop: &ActiveEventLoop, result: Result<()>) {
        if let Err(e) = result {
            eprintln!("[ventana] {e:#}");
            self.error = Some(e);
            event_loop.exit();
        }
    }
}

impl ApplicationHandler<Wake> for Host {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_none() {
            let result = self.open(event_loop);
            self.check(event_loop, result);
        }
    }

    fn user_event(&mut self, _: &ActiveEventLoop, event: Wake) {
        self.app.remember();
        let (Some(window), Some(gfx)) = (&self.window, &mut self.gfx) else { return };
        if let Wake::Accessibility(event) = event {
            match event.window_event {
                accesskit_winit::WindowEvent::InitialTreeRequested => gfx.ctx.enable_accesskit(),
                accesskit_winit::WindowEvent::ActionRequested(request) => {
                    gfx.input.on_accesskit_action_request(request)
                }
                accesskit_winit::WindowEvent::AccessibilityDeactivated => gfx.ctx.disable_accesskit(),
            }
        }
        window.request_redraw();
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let (Some(window), Some(gfx)) = (&self.window, &mut self.gfx) else { return };
        let repaint = gfx.input.on_window_event(window, &event).repaint;
        // egui-winit también lo pide al redibujar; hacerle caso ahí sería un ciclo sin fin.
        if repaint && !matches!(event, WindowEvent::RedrawRequested) {
            window.request_redraw();
        }
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(_) => window.request_redraw(),
            WindowEvent::RedrawRequested => {
                let result = self.draw(event_loop);
                self.check(event_loop, result);
                match self.app.quit {
                    Some(Quit::Installed) => event_loop.exit(),
                    // Sin despedirse de la sala: la versión nueva vuelve a ella.
                    Some(Quit::Updated) => std::process::exit(guard::REPLACED),
                    None => {}
                }
            }
            _ => {}
        }
    }

    /// Despedirse de la sala lleva un momento; oculta, quien la reabra no se topa con esta.
    fn exiting(&mut self, _: &ActiveEventLoop) {
        if let Some(window) = &self.window {
            window.set_visible(false);
        }
    }

    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: winit::event::StartCause) {
        if let winit::event::StartCause::ResumeTimeReached { .. } = cause {
            event_loop.set_control_flow(ControlFlow::Wait);
            if let Some(window) = &self.window {
                window.request_redraw();
            }
        }
    }
}

/// Direct3D 11 y egui sobre una ventana.
struct Gfx {
    ctx: egui::Context,
    input: egui_winit::State,
    renderer: egui_directx11::Renderer,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain1,
    size: Size,
    pictures: Vec<Picture>,
}

/// Una textura de un video que se está mirando, abierta desde el dispositivo de la ventana.
struct Picture {
    from: Feed,
    id: SharedId,
    texture: egui::TextureId,
    size: Size,
}

impl Gfx {
    fn new(window: &Window, event_loop: &ActiveEventLoop, proxy: &EventLoopProxy<Wake>) -> Result<Self> {
        let RawWindowHandle::Win32(handle) = window.window_handle()?.as_raw() else {
            anyhow::bail!("no es una ventana de Windows");
        };
        let Gpu { device, context } = Gpu::for_window()?;
        let size = window.inner_size();
        let description = DXGI_SWAP_CHAIN_DESC1 {
            Width: size.width,
            Height: size.height,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            // Con un juego al frente la GPU tarda en atender cada cuadro: con dos, la ventana esperaba a
            // que saliera uno para dibujar el siguiente y mostraba la mitad.
            BufferCount: 3,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            Scaling: DXGI_SCALING_NONE,
            ..Default::default()
        };
        let swap_chain = unsafe {
            let hwnd = HWND(handle.hwnd.get() as _);
            let adapter = device.cast::<IDXGIDevice>()?.GetAdapter()?;
            let factory: IDXGIFactory2 = adapter.GetParent()?;
            let swap_chain = factory.CreateSwapChainForHwnd(&device, hwnd, &description, None, None)?;
            factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER)?;
            swap_chain
        };

        let ctx = egui::Context::default();
        ui::style(&ctx);
        let mut input = egui_winit::State::new(ctx.clone(), ctx.viewport_id(), window, None, None, None);
        // shortcut: si se pierde la GPU, el lector de pantalla no vuelve hasta reabrir la app;
        // resolverlo exige conservar el adaptador entre dispositivos.
        if !window.is_visible().unwrap_or(true) {
            input.init_accesskit(event_loop, window, proxy.clone());
        }
        let renderer = egui_directx11::Renderer::new(&device)?;
        Ok(Self {
            ctx,
            input,
            renderer,
            device,
            context,
            swap_chain,
            size: size.into(),
            pictures: Vec::new(),
        })
    }

    fn draw(&mut self, window: &Window, app: &mut ui::App, event_loop: &ActiveEventLoop) -> Result<()> {
        let size: Size = window.inner_size().into();
        self.open_pictures(app)?;
        if let Some(info) = self.input.egui_input_mut().viewports.get_mut(&egui::ViewportId::ROOT) {
            info.maximized = Some(window.is_maximized());
        }
        let raw_input = self.input.take_egui_input(window);
        let output = self.ctx.run_ui(raw_input, |ui| app.show(ui));
        let (shapes, platform, viewports) = egui_directx11::split_output(output);
        for command in &platform.commands {
            if let egui::OutputCommand::OpenUrl(link) = command {
                links::open(link.url.clone());
            }
        }
        self.input.handle_platform_output(window, platform);
        if app.fullscreen() != window.fullscreen().is_some() {
            window.set_fullscreen(app.fullscreen().then_some(Fullscreen::Borderless(None)));
        }

        unsafe {
            if self.size != size {
                self.swap_chain.ResizeBuffers(
                    0,
                    size.0,
                    size.1,
                    DXGI_FORMAT_UNKNOWN,
                    DXGI_SWAP_CHAIN_FLAG(0),
                )?;
                self.size = size;
            }
            let buffer: ID3D11Texture2D = self.swap_chain.GetBuffer(0)?;
            let mut target = None;
            self.device.CreateRenderTargetView(&buffer, None, Some(&mut target))?;
            let target = target.context("sin destino de dibujo")?;
            self.renderer.render(&self.context, &target, &self.ctx, shapes)?;
            // Sin esto ResizeBuffers falla: el contexto seguiría usando el búfer viejo.
            self.context.OMSetRenderTargets(None, None);
            self.swap_chain.Present(1, DXGI_PRESENT(0)).ok()?;
        }

        let asked = |v: &egui::ViewportOutput| v.commands.contains(&egui::ViewportCommand::RequestPaste);
        if viewports.values().any(asked)
            && let Some(text) = self.input.clipboard_text()
        {
            self.input.egui_input_mut().events.push(egui::Event::Paste(text)); // Lo recibe el próximo cuadro.
        }
        for command in viewports.values().flat_map(|v| &v.commands) {
            match command {
                egui::ViewportCommand::Close => event_loop.exit(),
                egui::ViewportCommand::Minimized(small) => window.set_minimized(*small),
                egui::ViewportCommand::Maximized(big) => window.set_maximized(*big),
                _ => {}
            }
        }
        // egui pide otro cuadro solo si algo cambió; quieta, la ventana no consume nada.
        match viewports.values().map(|v| v.repaint_delay).min() {
            Some(delay) if delay.is_zero() => window.request_redraw(),
            Some(delay) => event_loop.set_control_flow(
                Instant::now().checked_add(delay).map_or(ControlFlow::Wait, ControlFlow::WaitUntil),
            ),
            None => {}
        }
        Ok(())
    }
}

impl Gfx {
    /// Abre los videos nuevos y suelta los que ya no se miran.
    fn open_pictures(&mut self, app: &mut ui::App) -> Result<()> {
        let wanted = app.screens();
        // Un video rota entre pocas texturas y se conservan abiertas; las de otro tamaño ya no vuelven.
        let current = |p: &Picture| wanted.iter().any(|(from, _, size)| p.from == *from && p.size == *size);
        for old in self.pictures.extract_if(.., |p| !current(p)) {
            self.renderer.unregister_user_texture(old.texture);
        }
        for &(from, id, size) in &wanted {
            if self.pictures.iter().all(|p| p.id != id) {
                // Si justo cambió, la siguiente viene en camino; si se perdió la GPU, lo dirá el dibujo.
                let Ok(texture) = id.open(&self.device) else { continue };
                let mut view = None;
                unsafe { self.device.CreateShaderResourceView(&texture, None, Some(&mut view))? };
                let texture = self.renderer.register_user_texture(view.context("sin vista del video")?);
                self.pictures.push(Picture { from, id, texture, size });
                // Un video que se reinició con el mismo tamaño trae texturas nuevas.
                if self.pictures.iter().filter(|p| p.from == from).count() > stream::REEL
                    && let Some(oldest) = self.pictures.iter().position(|p| p.from == from)
                {
                    self.renderer.unregister_user_texture(self.pictures.remove(oldest).texture);
                }
            }
        }
        let shown = self.pictures.iter().filter(|p| wanted.iter().any(|(_, id, _)| p.id == *id));
        app.pictures = shown.map(|p| (p.from, (p.texture, p.size))).collect();
        Ok(())
    }
}
