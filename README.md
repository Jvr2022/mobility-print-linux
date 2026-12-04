<p align="center">
  <a href="docs/images/printer-manager.png">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="docs/images/banner-dark.png">
      <img src="docs/images/banner.png" width="1120" alt="Mobility Print for Linux. View a full-size printer manager screenshot.">
    </picture>
  </a>
</p>

<p align="center">
  <a href="docs/install.md"><strong>Install</strong></a>
  ·
  <a href="#print-your-first-page">Get started</a>
  ·
  <a href="docs/README.md">Docs</a>
</p>

We wanted to use the same printer link everyone else at school gets. Open a PaperCut Mobility Print link and pick a printer. It shows up in your usual Linux print dialog.

> [!NOTE]
> Mobility Print for Linux is an independent project. PaperCut and Mobility Print are names of PaperCut Software.

## What you can do

- **Find your printers.** Use a setup link on the school network or a Cloud Print invitation when you’re away.
- **Sign in when you print.** The app opens a sign-in window when a job needs your school credentials.
- **See what happened to your job.** Open **Printers** to watch the queue, cancel a job, or send a test page.
- **Manage your printers.** Set a default printer, pause a queue, or remove a printer you no longer use.

## Install

Mobility Print supports **Arch Linux** and **Debian 12 and 13** on x86-64. The [install guide](docs/install.md) explains how to install an existing package or build one from this checkout.

## Print your first page

1. Open your Cloud Print invitation and choose **Open Mobility Print**. You can also paste your setup link under **Add printer** in the app.
2. Select your printer and follow the setup prompts. Approve the installation if your desktop asks.
3. Print from your usual app and sign in if prompted. For a secure-release queue, release the job at the printer after it has been sent.

<p align="center">
  <img src="docs/images/print-sent.png" width="448" alt="The sign-in window confirms that the job reached the printer queue">
</p>

On the school network, you can leave the setup field blank to look for printers nearby. See [School setup and troubleshooting](docs/school-setup.md) for Cloud Print compatibility, missing sign-in prompts, and expired invitations.

## Contributing

If you find a problem, include your distro, the kind of setup link you used, and what the print queue showed. Keep invitation links and credentials out of reports.

If you’d like to send a pull request, run the checks in [Build from source](docs/building.md) first. The desktop app uses Rust, CUPS, and [Slint Material Components](https://material.slint.dev/). See [Packaging and releases](docs/releases.md) for installer builds.

Project source is [MIT licensed](LICENSE). The installers include the third-party license notices.
