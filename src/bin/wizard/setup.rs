use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Result, anyhow};
use mobility_print_linux::printer::Printer;
use mobility_print_linux::setup_protocol::{
    InstallResult, PrintStatus, PrinterOverview, Request, is_cloud_invitation,
};
use serde::de::DeserializeOwned;
use slint::{CloseRequestResponse, ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel};
use zeroize::Zeroizing;

use super::manager::{Confirmation, Manager};
use super::{
    MainWindow, MenuItem, NoticeKind, Options, Page, PrinterChoice, call_worker, run_background,
};

pub(super) fn run(options: Options, link: Option<Zeroizing<String>>) -> Result<()> {
    let ui = MainWindow::new()?;
    let choices = Rc::new(VecModel::default());
    ui.set_choices(ModelRc::from(choices.clone()));
    ui.set_version(env!("CARGO_PKG_VERSION").into());
    let wizard = Rc::new(Wizard {
        ui: ui.as_weak(),
        options,
        invitation: RefCell::new(None),
        busy: Cell::new(false),
        refreshing: Cell::new(false),
        request_number: Cell::new(0),
        printers: RefCell::new(Vec::new()),
        choices,
        groups: RefCell::new(VecDeque::new()),
        installed: RefCell::new(BTreeMap::new()),
        test_job: Cell::new(None),
        manager: Manager::default(),
    });
    wizard.bind(&ui);
    wizard.bind_manager(&ui);

    let timer = Timer::default();
    let owner = Rc::downgrade(&wizard);
    timer.start(TimerMode::Repeated, Duration::from_secs(2), move || {
        if let Some(wizard) = owner.upgrade() {
            wizard.refresh_live();
        }
    });

    ui.show()?;
    if let Some(link) = link.filter(|link| !link.trim().is_empty()) {
        wizard.show(Page::Connect);
        if url::Url::parse(&link).is_ok_and(|url| is_cloud_invitation(&url)) {
            wizard.invitation.replace(Some(link));
            ui.set_private_invitation(true);
        } else {
            ui.set_setup_link(link.as_str().into());
        }
        wizard.next();
    } else {
        wizard.open_manager();
    }
    slint::run_event_loop()?;
    Ok(())
}

pub(super) struct Wizard {
    pub(super) ui: slint::Weak<MainWindow>,
    pub(super) options: Options,
    pub(super) manager: Manager,
    invitation: RefCell<Option<Zeroizing<String>>>,
    busy: Cell<bool>,
    refreshing: Cell<bool>,
    request_number: Cell<u64>,
    printers: RefCell<Vec<Printer>>,
    choices: Rc<VecModel<PrinterChoice>>,
    groups: RefCell<VecDeque<Vec<Printer>>>,
    installed: RefCell<BTreeMap<String, InstallResult>>,
    test_job: Cell<Option<i32>>,
}

impl Wizard {
    fn bind(self: &Rc<Self>, ui: &MainWindow) {
        let wizard = self.clone();
        ui.on_next(move || wizard.next());
        let wizard = self.clone();
        ui.on_back(move || wizard.back());
        let wizard = self.clone();
        ui.on_clear_invitation(move || {
            wizard.invitation.take();
            let ui = wizard.ui.unwrap();
            ui.set_private_invitation(false);
            ui.set_setup_link("".into());
            ui.set_notice("".into());
            ui.invoke_focus_link();
        });
        let wizard = self.clone();
        ui.on_select_choice(move |index, selected| {
            let index = index as usize;
            if let Some(mut choice) = wizard.choices.row_data(index)
                && !choice.installed
            {
                choice.selected = selected;
                wizard.choices.set_row_data(index, choice);
                wizard.update_controls();
            }
        });
        let wizard = self.clone();
        ui.on_test_page(move || wizard.test_page());
        let wizard = self.clone();
        ui.window().on_close_requested(move || {
            if wizard.busy.get() {
                CloseRequestResponse::KeepWindowShown
            } else {
                CloseRequestResponse::HideWindow
            }
        });
    }

    fn show(&self, page: Page) {
        let ui = self.ui.unwrap();
        ui.set_page(page);
        ui.set_notice("".into());
        ui.set_test_notice("".into());
        self.test_job.set(None);
        self.update_controls();
    }

    fn update_controls(&self) {
        let ui = self.ui.unwrap();
        let page = ui.get_page();
        let count = self.choices.iter().filter(|choice| choice.selected).count();
        let cloud = self
            .printers
            .borrow()
            .first()
            .is_some_and(|printer| printer.cloud.is_some());
        let any_installed = !self.installed.borrow().is_empty();
        let title = match page {
            Page::Manage => "Add printer",
            Page::Connect => "Find printers",
            Page::Printers if cloud && count == 1 => "Install printer",
            Page::Printers if cloud && count > 1 => "Install printers",
            Page::Printers if count == 0 && any_installed => "Continue",
            Page::Printers => "Next",
            Page::SignIn => "Install printers",
            Page::Finish => "Done",
        };
        let secure = self
            .groups
            .borrow()
            .front()
            .is_some_and(|group| group[0].uri.scheme() == "ipps");
        ui.set_selection_count(if count == 1 {
            "1 printer selected".into()
        } else {
            format!("{count} printers selected").into()
        });
        ui.set_primary_label(title.into());
        ui.set_can_continue(
            !self.busy.get()
                && (page != Page::Printers || count > 0 || any_installed)
                && (page != Page::SignIn || secure),
        );
    }

    pub(super) fn show_error(&self, message: impl Into<slint::SharedString>) {
        let ui = self.ui.unwrap();
        ui.set_notice_kind(NoticeKind::Error);
        ui.set_notice(message.into());
    }

    fn back(self: &Rc<Self>) {
        if self.busy.get() {
            return;
        }
        let ui = self.ui.unwrap();
        self.groups.borrow_mut().clear();
        ui.set_username("".into());
        ui.set_password("".into());
        match ui.get_page() {
            Page::Connect => self.open_manager(),
            Page::SignIn => self.show(Page::Printers),
            Page::Printers => {
                self.show(Page::Connect);
                ui.invoke_focus_link();
            }
            _ => {}
        }
    }

    fn next(self: &Rc<Self>) {
        let ui = self.ui.unwrap();
        if !ui.get_can_continue() {
            return;
        }
        match ui.get_page() {
            Page::Manage => {
                self.installed.borrow_mut().clear();
                self.invitation.take();
                ui.set_private_invitation(false);
                ui.set_setup_link("".into());
                self.show(Page::Connect);
                ui.invoke_focus_link();
            }
            Page::Connect => self.request(
                "Finding printers…",
                Request::Discover {
                    address: self
                        .invitation
                        .borrow()
                        .as_ref()
                        .map_or_else(|| ui.get_setup_link().to_string(), |link| link.to_string()),
                },
                |wizard, result| wizard.discovered(result),
            ),
            Page::Printers => self.prepare_groups(),
            Page::SignIn => self.install(),
            Page::Finish => self.open_manager(),
        }
    }

    fn open_manager(self: &Rc<Self>) {
        self.show(Page::Manage);
        self.refresh_printers();
    }

    pub(super) fn refresh_printers(self: &Rc<Self>) {
        self.request(
            "Loading printers…",
            Request::PrinterOverview,
            |wizard, result| wizard.show_overview(result),
        );
    }

    fn refresh_live(self: &Rc<Self>) {
        let page = self.ui.unwrap().get_page();
        let test_job = self.test_job.get();
        if self.busy.get()
            || (page != Page::Manage && test_job.is_none())
            || self.refreshing.replace(true)
        {
            return;
        }

        let request_number = self.request_number.get();
        let options = self.options.clone();
        let owner = Rc::downgrade(self);
        run_background(
            move || {
                let overview =
                    (page == Page::Manage).then(|| call_worker(&options, Request::PrinterOverview));
                let test_status =
                    test_job.map(|id| call_worker(&options, Request::PrintJobStatus { id }));
                (overview, test_status)
            },
            move |result| {
                let Some(wizard) = owner.upgrade() else {
                    return;
                };
                wizard.refreshing.set(false);
                if wizard.request_number.get() != request_number
                    || wizard.ui.unwrap().get_page() != page
                {
                    return;
                }
                if let Some((overview, test_status)) = result {
                    if let Some(Ok(data)) = overview {
                        wizard.manager.update(&wizard.ui.unwrap(), data);
                    }
                    if let Some(status) = test_status {
                        wizard.show_test_status(status);
                    }
                }
            },
        );
    }

    fn discovered(&self, result: Result<Vec<Printer>>) {
        let printers = match result {
            Ok(printers) if !printers.is_empty() => printers,
            Ok(_) => {
                self.show_error(
                    "No printers found. Check the setup link or connect to the school network.",
                );
                return;
            }
            Err(error) => {
                self.show_error(error.to_string());
                return;
            }
        };
        let one_printer = printers.len() == 1;
        let installed = self.installed.borrow();
        self.choices.set_vec(
            printers
                .iter()
                .map(|printer| {
                    let origin = if printer.cloud.is_some() {
                        "PaperCut Cloud Print"
                    } else {
                        printer.uri.authority()
                    };
                    let description = match (printer.authentication, printer.cloud.is_some()) {
                        (true, true) => format!("{origin} · Sign in when you print"),
                        (true, false) => format!("{origin} · School account required"),
                        _ => origin.into(),
                    };
                    let installed = installed.contains_key(printer.uri.as_str());
                    PrinterChoice {
                        name: printer.name.as_str().into(),
                        description: description.into(),
                        selected: one_printer && !installed,
                        installed,
                    }
                })
                .collect::<Vec<_>>(),
        );
        drop(installed);
        self.printers.replace(printers);
        self.show(Page::Printers);
    }

    fn prepare_groups(self: &Rc<Self>) {
        let mut groups = BTreeMap::<_, Vec<_>>::new();
        for (printer, choice) in self.printers.borrow().iter().zip(self.choices.iter()) {
            if choice.selected {
                let uri = &printer.uri;
                groups
                    .entry((uri.scheme().to_owned(), uri.authority().to_owned()))
                    .or_default()
                    .push(printer.clone());
            }
        }
        if groups.values().any(|group| group.len() > 20) {
            self.show_error("Select up to 20 printers per server.");
            return;
        }
        *self.groups.borrow_mut() = groups.into_values().collect();
        self.continue_setup();
    }

    fn continue_setup(self: &Rc<Self>) {
        let pending = self.groups.borrow();
        let Some(group) = pending.front() else {
            self.finish();
            return;
        };
        if requires_account(group) {
            let server = group[0].uri.authority().to_owned();
            let secure = group[0].uri.scheme() == "ipps";
            drop(pending);
            let ui = self.ui.unwrap();
            ui.set_username("".into());
            ui.set_password("".into());
            ui.set_account_server(server.into());
            self.show(Page::SignIn);
            if secure {
                ui.invoke_focus_username();
            } else {
                self.show_error(
                    "This printer requires a trusted HTTPS setup link from your school.",
                );
            }
        } else {
            drop(pending);
            self.install();
        }
    }

    fn install(self: &Rc<Self>) {
        let Some(printers) = self.groups.borrow().front().cloned() else {
            return;
        };
        let ui = self.ui.unwrap();
        let (username, password) = if requires_account(&printers) {
            let username = ui.get_username().trim().to_owned();
            let password = ui.get_password();
            if username.is_empty() || password.is_empty() {
                self.show_error("Enter your username and password.");
                return;
            }
            (username, password.to_string())
        } else {
            (String::new(), String::new())
        };
        ui.set_password("".into());
        self.request(
            "Installing printers…",
            Request::Install {
                printers,
                username,
                password,
            },
            Self::installed,
        );
    }

    fn installed(self: &Rc<Self>, results: Result<Vec<InstallResult>>) {
        let results = match results {
            Ok(results) => results,
            Err(error) => {
                self.show_error(error.to_string());
                self.ui.unwrap().invoke_focus_password();
                return;
            }
        };
        let mut groups = self.groups.borrow_mut();
        if groups
            .front()
            .is_none_or(|printers| printers.len() != results.len())
        {
            self.show_error("The setup service returned incomplete results.");
            return;
        }
        let Some(printers) = groups.pop_front() else {
            return;
        };
        let mut failures = Vec::new();
        let mut retry = Vec::new();
        let mut installed = self.installed.borrow_mut();
        for (printer, result) in printers.into_iter().zip(results) {
            if let Some(error) = &result.error {
                failures.push(format!("{}: {error}", printer.name));
                retry.push(printer);
            } else {
                installed.insert(printer.uri.as_str().into(), result);
            }
        }
        let retrying = !retry.is_empty();
        if retrying {
            groups.push_front(retry);
        }
        drop(groups);
        for (index, printer) in self.printers.borrow().iter().enumerate() {
            if installed.contains_key(printer.uri.as_str())
                && let Some(mut choice) = self.choices.row_data(index)
            {
                choice.selected = false;
                choice.installed = true;
                self.choices.set_row_data(index, choice);
            }
        }
        drop(installed);
        self.update_controls();
        if retrying {
            self.show_error(failures.join("\n"));
        } else {
            self.continue_setup();
        }
    }

    fn finish(&self) {
        let ui = self.ui.unwrap();
        let items: Vec<_> = self
            .installed
            .borrow()
            .values()
            .map(|printer| MenuItem {
                text: printer.name.as_str().into(),
                enabled: true,
                ..MenuItem::default()
            })
            .collect();
        ui.set_installed(items.as_slice().into());
        ui.set_test_printer(if items.len() == 1 { 0 } else { -1 });
        self.show(Page::Finish);
    }

    fn test_page(self: &Rc<Self>) {
        let ui = self.ui.unwrap();
        let queue = if ui.get_page() == Page::Manage {
            Some(ui.get_selected_name().to_string()).filter(|name| !name.is_empty())
        } else {
            self.installed
                .borrow()
                .values()
                .nth(ui.get_test_printer() as usize)
                .map(|printer| printer.queue.clone())
        };
        let Some(queue) = queue else { return };
        self.test_job.set(None);
        ui.set_test_notice("".into());
        ui.set_test_queue_name(queue.as_str().into());
        self.request(
            "Submitting the test page…",
            Request::TestPage { queue },
            |wizard, result| match result {
                Ok(id) => {
                    wizard.test_job.set(Some(id));
                    wizard.show_test_status(Ok(PrintStatus::Queued));
                    wizard.refresh_live();
                }
                Err(error) => wizard.show_error(error.to_string()),
            },
        );
    }

    fn show_test_status(&self, status: Result<PrintStatus>) {
        let (message, kind) = match status {
            Ok(PrintStatus::Queued) => ("Test page queued.", NoticeKind::Info),
            Ok(PrintStatus::Sending) => ("Sending the test page…", NoticeKind::Info),
            Ok(PrintStatus::NeedsPassword) => ("Sign in to send the test page.", NoticeKind::Info),
            Ok(PrintStatus::Held) => (
                "The print queue is holding the test page.",
                NoticeKind::Info,
            ),
            Ok(PrintStatus::Sent) => ("Test page sent to the printer queue.", NoticeKind::Success),
            Ok(PrintStatus::Canceled) => ("Test page canceled.", NoticeKind::Info),
            Ok(PrintStatus::Failed) => ("Could not send the test page.", NoticeKind::Error),
            Err(_) => ("Test page status unavailable.", NoticeKind::Error),
        };
        if matches!(
            status,
            Ok(PrintStatus::Sent | PrintStatus::Canceled | PrintStatus::Failed)
        ) {
            self.test_job.set(None);
        }
        let ui = self.ui.unwrap();
        ui.set_test_kind(kind);
        ui.set_test_notice(message.into());
    }

    pub(super) fn request<T: DeserializeOwned + Send + 'static>(
        self: &Rc<Self>,
        progress: &str,
        request: Request,
        on_complete: impl FnOnce(&Rc<Self>, Result<T>) + 'static,
    ) {
        if self.busy.replace(true) {
            return;
        }
        self.request_number.set(self.request_number.get() + 1);
        let ui = self.ui.unwrap();
        ui.set_busy(true);
        ui.set_notice("".into());
        ui.set_activity(progress.into());
        self.update_controls();

        let options = self.options.clone();
        let owner = Rc::downgrade(self);
        run_background(
            move || call_worker(&options, request),
            move |result| {
                let Some(wizard) = owner.upgrade() else {
                    return;
                };
                let result = result
                    .unwrap_or_else(|| Err(anyhow!("The setup service stopped unexpectedly.")));
                wizard.busy.set(false);
                let ui = wizard.ui.unwrap();
                ui.set_busy(false);
                ui.set_activity("".into());
                wizard.update_controls();
                on_complete(&wizard, result);
            },
        );
    }

    pub(super) fn show_overview(&self, result: Result<PrinterOverview>) {
        let ui = self.ui.unwrap();
        ui.set_loaded(true);
        match result {
            Ok(data) => self.manager.update(&ui, data),
            Err(error) => self.show_error(error.to_string()),
        }
    }

    pub(super) fn confirm(&self, action: Confirmation, title: &str, message: &str, button: &str) {
        self.manager.confirmation.replace(Some(action));
        let ui = self.ui.unwrap();
        ui.set_confirm_title(title.into());
        ui.set_confirm_text(message.into());
        ui.set_confirm_action(button.into());
        ui.invoke_open_confirmation();
    }
}

fn requires_account(printers: &[Printer]) -> bool {
    printers
        .iter()
        .any(|printer| printer.authentication && printer.cloud.is_none())
}
