<h1 align="center">School setup and troubleshooting</h1>

<p align="center">Share a setup link, connect away from school, and check a held job.</p>

<p align="center">
  <a href="README.md">Docs home</a>
  ·
  <a href="install.md">Install</a>
  ·
  <a href="#when-a-job-gets-stuck">Troubleshoot a job</a>
</p>

## Help students connect

Share your school's Mobility Print setup link. If you have enabled Cloud Print, share the Cloud Print invitation so students can use the printer away from school. Cloud Print supports username and password authentication. Google SSO is currently unavailable.

On the school network, students can leave the setup field blank to find printers through Avahi. This relies on working `.local` name resolution. Use a direct setup link if your school publishes printers through corporate DNS.

## Link from a school portal

To open the Linux wizard directly, percent-encode your full setup URL and add it as the `url` parameter.

```text
mobility-print://setup?url=https%3A%2F%2Fprint.school.example%3A9164%2Fsetup
```

For a standard HTTP setup link on port 9163, the wizard tries HTTPS on port 9164. The TLS certificate must match the server name. If your school uses an internal CA, install it in the system trust store.

- [Configure PaperCut Cloud Print](https://www.papercut.com/help/manuals/mobility-print/setting-up-cloud-print-for-mobility-print/configure-cloud-print/)
- [Configure a trusted certificate](https://www.papercut.com/help/manuals/mobility-print/set-up/configure/advanced-configuration/implement-a-trusted-ssl-certificate-for-the-mobility-print-administrator-interface/)

## When a job gets stuck

| What you see | What to try |
| --- | --- |
| The browser opens an app chooser | Check that [Mobility Print is installed](install.md), or paste the setup link into **Add printer**. |
| Local discovery finds no printers | Connect to the school network. Check `avahi-daemon.service` and test name resolution for a known server with `getent hosts print.school.example.local`. |
| The job asks for sign-in | Select the printer in **Printers** and choose **Sign in** next to the job. See [First launch](install.md#first-launch) if automatic prompts are missing. |
| The job was sent and you still need the page | If your school uses secure release, check for the job at the printer. **Print job sent** means the queue received it. |
| The invitation expired | Add the same printer using a current invitation, then resubmit any affected jobs. |

On managed machines, Polkit may ask for administrator approval. Queues set up by the app are restricted to the local account that added them. Queue tokens are stored in root-only files under `/var/lib/mobility-print`.

When reporting an issue, include your distro, app version, and whether you used local or Cloud Print setup. Keep school credentials, invitations, and print tokens out of logs and screenshots.
