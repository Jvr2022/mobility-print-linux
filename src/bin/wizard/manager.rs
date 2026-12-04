use std::cell::RefCell;
use std::process::Command;
use std::rc::Rc;

use mobility_print_linux::setup_protocol::{
    JobState, PrinterOverview, QueueAction, QueueState, Request,
};

use super::setup::Wizard;
use super::{JobRow, MainWindow, PrinterRow};

pub(super) enum Confirmation {
    RemovePrinter(String),
    CancelJob(i32),
}

#[derive(Default)]
pub(super) struct Manager {
    data: RefCell<PrinterOverview>,
    pub(super) confirmation: RefCell<Option<Confirmation>>,
}

impl Manager {
    pub(super) fn update(&self, ui: &MainWindow, data: PrinterOverview) {
        let mut current = self.data.borrow_mut();
        if current.queues != data.queues {
            let rows: Vec<_> = data
                .queues
                .iter()
                .map(|printer| PrinterRow {
                    name: printer.name.as_str().into(),
                    description: printer.description.as_str().into(),
                    subtitle: if printer.is_default {
                        "Default printer".into()
                    } else if printer.name != printer.description {
                        printer.name.as_str().into()
                    } else {
                        "".into()
                    },
                })
                .collect();
            ui.set_printers(rows.as_slice().into());
        }
        if *current == data {
            return;
        }
        *current = data;
        let selected = ui.get_selected_name();
        let name = current
            .queues
            .iter()
            .find(|queue| queue.name == selected.as_str())
            .or_else(|| current.queues.first())
            .map(|queue| queue.name.clone())
            .unwrap_or_default();
        drop(current);
        self.select(ui, &name);
    }

    fn select(&self, ui: &MainWindow, name: &str) {
        let data = self.data.borrow();
        let Some(queue) = data.queues.iter().find(|queue| queue.name == name) else {
            ui.set_selected_name("".into());
            ui.set_jobs(Default::default());
            return;
        };
        let status = match queue.state {
            QueueState::Paused => "Paused",
            _ if !queue.accepting_jobs => "Not accepting jobs",
            QueueState::Ready => "Ready",
            QueueState::Printing => "Printing",
            QueueState::Unknown => "Status unavailable",
        };
        ui.set_selected_name(name.into());
        ui.set_selected_description(queue.description.as_str().into());
        ui.set_selected_status(status.into());
        ui.set_selected_active(
            matches!(queue.state, QueueState::Ready | QueueState::Printing) && queue.accepting_jobs,
        );
        ui.set_selected_default(queue.is_default);
        ui.set_selected_paused(queue.state == QueueState::Paused);
        ui.set_selected_accepting(queue.accepting_jobs);
        let jobs: Vec<_> = data
            .jobs
            .iter()
            .filter(|job| job.queue == name)
            .map(|job| JobRow {
                id: job.id,
                title: if job.title.trim().is_empty() {
                    format!("Job {}", job.id).into()
                } else {
                    job.title.as_str().into()
                },
                status: match job.state {
                    JobState::Held if job.needs_password => "Sign-in required",
                    JobState::Held => "Held",
                    JobState::Pending => "Queued",
                    JobState::Printing => "Printing",
                    JobState::Stopped => "Stopped",
                }
                .into(),
                needs_password: job.needs_password,
            })
            .collect();
        ui.set_jobs(jobs.as_slice().into());
    }
}

impl Wizard {
    pub(super) fn bind_manager(self: &Rc<Self>, ui: &MainWindow) {
        let wizard = self.clone();
        ui.on_refresh(move || wizard.refresh_printers());
        let wizard = self.clone();
        ui.on_select_printer(move |name| wizard.manager.select(&wizard.ui.unwrap(), &name));
        let wizard = self.clone();
        ui.on_make_default(move || {
            wizard.manage_queue(
                wizard.ui.unwrap().get_selected_name().to_string(),
                QueueAction::SetDefault,
            );
        });
        let wizard = self.clone();
        ui.on_toggle_pause(move || {
            let ui = wizard.ui.unwrap();
            let action = if ui.get_selected_paused() {
                QueueAction::Resume
            } else {
                QueueAction::Pause
            };
            wizard.manage_queue(ui.get_selected_name().to_string(), action);
        });
        let wizard = self.clone();
        ui.on_remove_printer(move || {
            let ui = wizard.ui.unwrap();
            wizard.confirm(
                Confirmation::RemovePrinter(ui.get_selected_name().to_string()),
                "Remove this printer?",
                &format!("{} will be removed from this computer. Any active jobs for it will be canceled.", ui.get_selected_description()),
                "Remove printer",
            );
        });
        let wizard = self.clone();
        ui.on_sign_in(move |id| {
            match Command::new(&wizard.options.backend)
                .args(["sign-in-job", &id.to_string()])
                .spawn()
            {
                Ok(mut child) => {
                    std::thread::spawn(move || {
                        let _ = child.wait();
                    });
                }
                Err(_) => wizard.show_error("Could not open the print sign-in window."),
            }
        });
        let wizard = self.clone();
        ui.on_cancel_job(move |id| {
            let data = wizard.manager.data.borrow();
            if let Some(job) = data.jobs.iter().find(|job| job.id == id) {
                wizard.confirm(
                    Confirmation::CancelJob(id),
                    "Cancel this print job?",
                    &job.title,
                    "Cancel job",
                );
            }
        });
        let wizard = self.clone();
        ui.on_confirm(move || match wizard.manager.confirmation.take() {
            Some(Confirmation::RemovePrinter(queue)) => {
                wizard.manage_queue(queue, QueueAction::Remove)
            }
            Some(Confirmation::CancelJob(id)) => wizard.request(
                "Canceling print job…",
                Request::CancelJob { id },
                |wizard, result| wizard.show_overview(result),
            ),
            None => {}
        });
    }

    fn manage_queue(self: &Rc<Self>, queue: String, operation: QueueAction) {
        self.request(
            "Updating printer…",
            Request::ManageQueue { queue, operation },
            |wizard, result| wizard.show_overview(result),
        );
    }
}
