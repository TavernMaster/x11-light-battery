use std::{sync::Arc, thread, time::Duration};

use anyhow::Result;

use crate::app::{Control, Display};

const TITLE: &str = "Mouse Battery";
const LIGHTING: &str = "Подсветка по заряду";
const ANIMATION: &str = "Анимация зарядки";
const CLOSE: &str = "Закрыть";
const SIZE: u32 = 32;

fn description(display: &Display) -> String {
    let mut text = match display.charge {
        Some(percent) if display.charging => format!("{percent}% • зарядка"),
        Some(percent) => format!("{percent}%"),
        None => "Ожидание мыши".into(),
    };
    if !display.message.is_empty() {
        text.push_str(" • ");
        text.push_str(&display.message);
    }
    text
}

fn rgba(charge: Option<u8>) -> Vec<u8> {
    const GLYPHS: [[u8; 5]; 11] = [
        [7, 5, 5, 5, 7],
        [2, 6, 2, 2, 7],
        [7, 1, 7, 4, 7],
        [7, 1, 7, 1, 7],
        [5, 5, 7, 1, 1],
        [7, 4, 7, 1, 7],
        [7, 4, 7, 5, 7],
        [7, 1, 1, 1, 1],
        [7, 5, 7, 5, 7],
        [7, 5, 7, 1, 7],
        [0, 0, 7, 0, 0],
    ];
    let label = charge.map_or_else(|| "--".into(), |value| value.to_string());
    let mut pixels = vec![0; (SIZE * SIZE * 4) as usize];
    let scale = if label.len() == 3 { 2 } else { 4 };
    let width = (label.len() * 4 - 1) * scale;
    let left = (SIZE as usize - width) / 2;
    let top = (SIZE as usize - 5 * scale) / 2;
    let color = match charge {
        Some(0..=19) => [255, 108, 108, 255],
        Some(20..=49) => [255, 216, 99, 255],
        Some(_) => [159, 240, 156, 255],
        None => [220, 226, 236, 255],
    };
    for y in 1..31 {
        for x in 1..31 {
            if (3..29).contains(&x) || (3..29).contains(&y) {
                let offset = (y * SIZE as usize + x) * 4;
                pixels[offset..offset + 4].copy_from_slice(&[26, 34, 46, 255]);
            }
        }
    }
    for (index, digit) in label.bytes().enumerate() {
        let glyph = if digit == b'-' {
            10
        } else {
            (digit - b'0') as usize
        };
        for (row, mask) in GLYPHS[glyph].into_iter().enumerate() {
            for col in 0..3 {
                if mask & (4 >> col) == 0 {
                    continue;
                }
                for dy in 0..scale {
                    for dx in 0..scale {
                        let x = left + (index * 4 + col) * scale + dx;
                        let y = top + row * scale + dy;
                        let offset = (y * SIZE as usize + x) * 4;
                        pixels[offset..offset + 4].copy_from_slice(&color);
                    }
                }
            }
        }
    }
    pixels
}

fn drive(
    control: &Control,
    worker: impl FnOnce() -> Result<()> + Send + 'static,
    mut tick: impl FnMut(&Display),
) -> Result<()> {
    let worker = thread::spawn(worker);
    while !worker.is_finished() {
        let display = control.display.lock().expect("tray display lock").clone();
        tick(&display);
        thread::sleep(Duration::from_millis(75));
    }
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("mouse worker stopped unexpectedly"))?
}

#[cfg(windows)]
pub fn run(
    control: Arc<Control>,
    worker: impl FnOnce() -> Result<()> + Send + 'static,
) -> Result<()> {
    use std::sync::atomic::Ordering;

    use tray_icon::{
        Icon, TrayIconBuilder,
        menu::{CheckMenuItem, Menu, MenuEvent, MenuItem},
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
    };

    let mut previous = control.display.lock().expect("tray display lock").clone();
    let summary = MenuItem::new(TITLE, false, None);
    let lighting = CheckMenuItem::new(LIGHTING, true, previous.lighting, None);
    let animation = CheckMenuItem::new(ANIMATION, true, previous.animation, None);
    let close = MenuItem::new(CLOSE, true, None);
    let menu = Menu::new();
    menu.append_items(&[&summary, &lighting, &animation, &close])?;
    let tray = TrayIconBuilder::new()
        .with_tooltip(TITLE)
        .with_icon(Icon::from_rgba(rgba(None), SIZE, SIZE)?)
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(true)
        .build()?;
    drive(&control, worker, |display| {
        // The shell delivers both tray clicks and menu actions through this thread's message queue.
        unsafe {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if event.id == *lighting.id() {
                control.toggle.store(true, Ordering::Relaxed);
            }
            if event.id == *animation.id() {
                control.toggle_animation.store(true, Ordering::Relaxed);
            }
            if event.id == *close.id() {
                control.quit.store(true, Ordering::Relaxed);
            }
        }
        if *display != previous {
            let description = description(display);
            let tooltip = format!("{TITLE} · {description}");
            let tooltip: String = tooltip.chars().take(120).collect();
            let _ = tray.set_tooltip(Some(tooltip));
            summary.set_text(description);
            lighting.set_checked(display.lighting);
            animation.set_checked(display.animation);
            if display.charge != previous.charge
                && let Ok(icon) = Icon::from_rgba(rgba(display.charge), SIZE, SIZE)
            {
                let _ = tray.set_icon(Some(icon));
            }
            previous = display.clone();
        }
    })
}

#[cfg(windows)]
pub fn show_error(message: &str) {
    use windows::{
        Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW},
        core::{HSTRING, w},
    };

    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(message),
            w!("Mouse Battery"),
            MB_ICONERROR,
        );
    }
}

#[cfg(target_os = "linux")]
pub fn run(
    control: Arc<Control>,
    worker: impl FnOnce() -> Result<()> + Send + 'static,
) -> Result<()> {
    use std::sync::atomic::Ordering;

    use anyhow::Context;
    use ksni::{
        Icon, ToolTip, Tray,
        blocking::TrayMethods,
        menu::{CheckmarkItem, MenuItem, StandardItem},
    };

    struct Indicator {
        control: Arc<Control>,
        display: Display,
    }

    impl Tray for Indicator {
        fn id(&self) -> String {
            "x11-light-battery".into()
        }
        fn title(&self) -> String {
            TITLE.into()
        }
        fn tool_tip(&self) -> ToolTip {
            ToolTip {
                title: TITLE.into(),
                description: description(&self.display),
                ..ToolTip::default()
            }
        }
        fn icon_pixmap(&self) -> Vec<Icon> {
            let mut data = rgba(self.display.charge);
            for pixel in data.chunks_exact_mut(4) {
                pixel.rotate_right(1);
            }
            vec![Icon {
                width: SIZE as i32,
                height: SIZE as i32,
                data,
            }]
        }
        fn menu(&self) -> Vec<MenuItem<Self>> {
            vec![
                StandardItem {
                    label: description(&self.display),
                    enabled: false,
                    ..StandardItem::default()
                }
                .into(),
                CheckmarkItem {
                    label: LIGHTING.into(),
                    checked: self.display.lighting,
                    activate: Box::new(|tray: &mut Self| {
                        tray.control.toggle.store(true, Ordering::Relaxed);
                    }),
                    ..CheckmarkItem::default()
                }
                .into(),
                CheckmarkItem {
                    label: ANIMATION.into(),
                    checked: self.display.animation,
                    activate: Box::new(|tray: &mut Self| {
                        tray.control.toggle_animation.store(true, Ordering::Relaxed);
                    }),
                    ..CheckmarkItem::default()
                }
                .into(),
                StandardItem {
                    label: CLOSE.into(),
                    activate: Box::new(|tray: &mut Self| {
                        tray.control.quit.store(true, Ordering::Relaxed);
                    }),
                    ..StandardItem::default()
                }
                .into(),
            ]
        }
    }

    let mut previous = control.display.lock().expect("tray display lock").clone();
    let tray = Indicator {
        control: Arc::clone(&control),
        display: previous.clone(),
    }
    .spawn()
    .context("open the desktop tray (enable AppIndicator support on GNOME)")?;
    let result = drive(&control, worker, |display| {
        if *display != previous {
            tray.update(|tray| tray.display = display.clone());
            previous = display.clone();
        }
    });
    tray.shutdown().wait();
    result
}
