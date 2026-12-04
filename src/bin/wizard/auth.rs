use std::cell::Cell;
use std::process::ExitCode;
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::Result;
use gio::{glib, prelude::*};
use mobility_print_linux::setup_protocol::{PrintJob, PrintStatus, Request, SIGN_IN_DISMISSED};
use slint::winit_030::{WinitWindowAccessor, winit::window::UserAttentionType};
use slint::{CloseRequestResponse, ComponentHandle, LogicalSize, Timer, TimerMode};
use zeroize::Zeroizing;

use super::{NoticeKind, Options, SignInWindow, call_worker};

enum Update {
    Submitted,
    Status(PrintStatus),
    Unconfirmed,
    Error(String),
}

pub(super) fn run(options: Options, id: i32) -> Result<ExitCode> {
    let app = gio::Application::builder()
        .application_id(format!("org.mobility_print.SignIn.Job{id}"))
        .build();
    app.register(gio::Cancellable::NONE)?;
    if app.is_remote() {
        app.activate();
        return Ok(ExitCode::SUCCESS);
    }
    let job = call_worker::<PrintJob>(&options, Request::AuthenticationJob { id })?;
    let ui = SignInWindow::new()?;

    let existing = ui.as_weak();
    app.connect_activate(move |_| {
        if let Some(ui) = existing.upgrade() {
            ui.window().with_winit_window(|window| {
                window.request_user_attention(Some(UserAttentionType::Critical));
                window.focus_window();
            });
        }
    });
    let desktop = Timer::default();
    desktop.start(TimerMode::Repeated, Duration::from_millis(80), move || {
        let context = glib::MainContext::default();
        while context.pending() {
            context.iteration(false);
        }
    });

    let outcome = Rc::new(Cell::new(ExitCode::from(SIGN_IN_DISMISSED)));
    let owner = ui.as_weak();
    ui.on_dismiss(move || {
        let ui = owner.unwrap();
        ui.set_password("".into());
        let _ = ui.hide();
    });
    let owner = ui.as_weak();
    ui.window().on_close_requested(move || {
        let ui = owner.unwrap();
        if ui.get_submitting() {
            CloseRequestResponse::KeepWindowShown
        } else {
            ui.set_password("".into());
            CloseRequestResponse::HideWindow
        }
    });
    let owner = ui.as_weak();
    let result = outcome.clone();
    ui.on_submit(move || {
        let ui = owner.unwrap();
        if ui.get_submitting() {
            return;
        }
        let username = ui.get_username().trim().to_owned();
        let password = Zeroizing::new(ui.get_password().to_string());
        if username.is_empty() || password.is_empty() {
            message(&ui, "Enter your username and password.", NoticeKind::Error);
            return;
        }
        ui.set_password("".into());
        ui.set_submitting(true);
        ui.set_notice("".into());

        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        let options = options.clone();
        std::thread::spawn(move || check_sign_in(&options, id, username, password, sender));
        let result = result.clone();
        let owner = ui.as_weak();
        let _ = slint::spawn_local(async move {
            let mut receiver = receiver;
            loop {
                let update = receiver.recv().await.unwrap_or(Update::Unconfirmed);
                let Some(ui) = owner.upgrade() else { break };
                if !apply_update(&ui, &result, update) {
                    break;
                }
            }
        });
    });
    ui.set_heading("Sign in to print".into());
    ui.set_queue(job.queue.into());
    ui.show()?;
    ui.invoke_focus_username();
    slint::run_event_loop()?;
    Ok(outcome.get())
}

fn apply_update(ui: &SignInWindow, outcome: &Cell<ExitCode>, update: Update) -> bool {
    ui.set_submitting(false);
    match update {
        Update::Submitted => {
            outcome.set(ExitCode::SUCCESS);
            ui.set_heading("Checking sign-in".into());
            show_form(ui, false);
            ui.set_waiting(true);
            ui.set_dismiss_label("Close".into());
            message(ui, "Waiting for the school printer…", NoticeKind::Info);
            ui.invoke_focus_dismiss();
            return true;
        }
        Update::Status(PrintStatus::Queued) => {
            message(ui, "Waiting in the print queue…", NoticeKind::Info);
            return true;
        }
        Update::Status(PrintStatus::Sending) => {
            message(ui, "Sending your print job…", NoticeKind::Info);
            return true;
        }
        Update::Status(PrintStatus::NeedsPassword) | Update::Error(_) => {
            let text = match update {
                Update::Error(error) => error,
                _ => {
                    "The printer still needs sign-in. Check your username and password.".to_owned()
                }
            };
            outcome.set(ExitCode::from(SIGN_IN_DISMISSED));
            ui.set_heading("Sign in to print".into());
            show_form(ui, true);
            ui.set_dismiss_label("Cancel".into());
            message(ui, &text, NoticeKind::Error);
            ui.invoke_focus_password();
        }
        Update::Status(status) => {
            let (title, text, kind) = match status {
                PrintStatus::Sent => (
                    "Print job sent",
                    "Your school sign-in worked. The job was sent to the printer queue.",
                    NoticeKind::Success,
                ),
                PrintStatus::Held => (
                    "Print job held",
                    "The print queue is holding this job. Check its status in Mobility Print.",
                    NoticeKind::Error,
                ),
                PrintStatus::Canceled => (
                    "Print job canceled",
                    "The job was canceled before it finished.",
                    NoticeKind::Error,
                ),
                PrintStatus::Failed => (
                    "Print job failed",
                    "The job could not be sent. Check the print queue before trying again.",
                    NoticeKind::Error,
                ),
                _ => unreachable!("pending states are handled above"),
            };
            ui.set_heading(title.into());
            ui.set_dismiss_label("Done".into());
            message(ui, text, kind);
        }
        Update::Unconfirmed => {
            ui.set_heading("Print status unavailable".into());
            show_form(ui, false);
            ui.set_dismiss_label("Close".into());
            message(
                ui,
                "Open Mobility Print to check the job’s last available status.",
                NoticeKind::Info,
            );
        }
    }
    ui.set_waiting(false);
    false
}

fn message(ui: &SignInWindow, text: &str, kind: NoticeKind) {
    ui.set_notice_kind(kind);
    ui.set_notice(text.into());
}

fn show_form(ui: &SignInWindow, visible: bool) {
    if ui.get_show_form() == visible {
        return;
    }
    ui.set_show_form(visible);
    let window = ui.window();
    let width = window.size().to_logical(window.scale_factor()).width;
    let height = if visible { 402.0 } else { 218.0 };
    window.set_size(LogicalSize::new(width, height));
}

fn check_sign_in(
    options: &Options,
    id: i32,
    username: String,
    password: Zeroizing<String>,
    updates: tokio::sync::mpsc::UnboundedSender<Update>,
) {
    if let Err(error) = call_worker::<bool>(
        options,
        Request::AuthenticateJob {
            id,
            username,
            password,
        },
    ) {
        let _ = updates.send(Update::Error(error.to_string()));
        return;
    }
    if updates.send(Update::Submitted).is_err() {
        return;
    }
    let deadline = Instant::now() + Duration::from_secs(360);
    loop {
        match call_worker::<PrintStatus>(options, Request::PrintJobStatus { id }) {
            Ok(status @ (PrintStatus::Queued | PrintStatus::Sending))
                if Instant::now() < deadline =>
            {
                if updates.send(Update::Status(status)).is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
            Ok(PrintStatus::Queued | PrintStatus::Sending) | Err(_) => {
                let _ = updates.send(Update::Unconfirmed);
                return;
            }
            Ok(status) => {
                let _ = updates.send(Update::Status(status));
                return;
            }
        }
    }
}
