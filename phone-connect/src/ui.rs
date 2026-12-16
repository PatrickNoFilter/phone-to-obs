//! GTK window for phone-connect.

use crate::supervisor::{Controller, Event, Options};
use gtk::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc;

pub fn run() {
    if gtk::init().is_err() {
        eprintln!("failed to initialize GTK");
        std::process::exit(1);
    }

    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title("Phone Connect");
    window.set_default_size(720, 480);
    window.set_position(gtk::WindowPosition::Center);
    window.set_border_width(12);

    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 8);
    window.add(&vbox);

    let status = gtk::Label::new(Some("Stopped"));
    status.set_xalign(0.0);
    vbox.pack_start(&status, false, false, 0);

    let options_box = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let screen = gtk::CheckButton::with_label("Screen (scrcpy → /dev/video10)");
    screen.set_active(true);
    let camera = gtk::CheckButton::with_label("Camera (ffmpeg → /dev/video11)");
    camera.set_active(true);
    let takeover = gtk::CheckButton::with_label("Take over video devices");
    takeover.set_active(true);
    takeover.set_tooltip_text(Some(
        "Stop phone-stream/phone-camera and kill processes holding /dev/video10/11 (including OBS)",
    ));
    options_box.pack_start(&screen, false, false, 0);
    options_box.pack_start(&camera, false, false, 0);
    options_box.pack_start(&takeover, false, false, 0);
    vbox.pack_start(&options_box, false, false, 0);

    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let start = gtk::Button::with_label("Start");
    start.style_context().add_class("suggested-action");
    let stop = gtk::Button::with_label("Stop");
    stop.set_sensitive(false);
    buttons.pack_start(&start, false, false, 0);
    buttons.pack_start(&stop, false, false, 0);
    vbox.pack_start(&buttons, false, false, 0);

    let text_view = gtk::TextView::new();
    text_view.set_editable(false);
    text_view.set_monospace(true);
    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Automatic)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .build();
    scrolled.add(&text_view);
    vbox.pack_start(&scrolled, true, true, 0);

    let buffer = text_view.buffer().expect("text view has a buffer");
    let controller: Rc<RefCell<Option<Controller>>> = Rc::new(RefCell::new(None));
    let receiver: Rc<RefCell<Option<mpsc::Receiver<Event>>>> = Rc::new(RefCell::new(None));

    // Start button.
    {
        let controller = Rc::clone(&controller);
        let receiver = Rc::clone(&receiver);
        let status = status.clone();
        let stop_button = stop.clone();
        let screen = screen.clone();
        let camera = camera.clone();
        let takeover = takeover.clone();
        start.connect_clicked(move |start_button| {
            let options = Options {
                screen: screen.is_active(),
                camera: camera.is_active(),
                takeover: takeover.is_active(),
            };
            if !options.screen && !options.camera {
                status.set_text("Select screen, camera or both");
                return;
            }
            let (tx, rx) = mpsc::channel();
            *receiver.borrow_mut() = Some(rx);
            *controller.borrow_mut() = Some(Controller::start(options, tx));
            status.set_text("Starting...");
            start_button.set_sensitive(false);
            stop_button.set_sensitive(true);
            screen.set_sensitive(false);
            camera.set_sensitive(false);
            takeover.set_sensitive(false);
        });
    }

    // Stop button.
    {
        let controller = Rc::clone(&controller);
        stop.connect_clicked(move |stop_button| {
            if let Some(controller) = controller.borrow_mut().as_mut() {
                controller.stop();
            }
            stop_button.set_sensitive(false);
        });
    }

    // Poll events from the supervisor thread.
    {
        let controller = Rc::clone(&controller);
        let receiver = Rc::clone(&receiver);
        let status = status.clone();
        let buffer = buffer.clone();
        let text_view = text_view.clone();
        let start = start.clone();
        let stop = stop.clone();
        let screen = screen.clone();
        let camera = camera.clone();
        let takeover = takeover.clone();
        gtk::glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
            let events: Vec<Event> = {
                let guard = receiver.borrow();
                match guard.as_ref() {
                    Some(rx) => {
                        let mut events = Vec::new();
                        while let Ok(event) = rx.try_recv() {
                            events.push(event);
                        }
                        events
                    }
                    None => Vec::new(),
                }
            };
            for event in events {
                match event {
                    Event::Status(text) => {
                        status.set_text(&text);
                        if text == "Stopped" {
                            start.set_sensitive(true);
                            stop.set_sensitive(false);
                            screen.set_sensitive(true);
                            camera.set_sensitive(true);
                            takeover.set_sensitive(true);
                            *receiver.borrow_mut() = None;
                            *controller.borrow_mut() = None;
                        }
                    }
                    Event::Log(text) => {
                        let mut end = buffer.end_iter();
                        buffer.insert(&mut end, &format!("{text}\n"));
                        text_view.scroll_to_iter(&mut end, 0.0, false, 0.0, 0.0);
                    }
                }
            }
            gtk::glib::ControlFlow::Continue
        });
    }

    // Closing the window stops the supervisor; Controller's Drop joins the
    // thread, which kills the stream processes.
    {
        let controller = Rc::clone(&controller);
        window.connect_destroy(move |_| {
            if let Some(controller) = controller.borrow_mut().as_mut() {
                controller.stop();
            }
            gtk::main_quit();
        });
    }

    window.show_all();
    gtk::main();
}
