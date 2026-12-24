# Vorkiri

[![Beta 0.1.0.32](docs/preview/version.png)](CHANGELOG.md) ![Windows 11 x64](docs/preview/platform.png) [![AGPL-3.0-or-later](docs/preview/license.png)](LICENSE)

**Voice rooms and chat for friends on your own server.** Talk, share your screen and exchange files. One person sets up the server from Windows. Everyone else connects with an invitation.

**[Beta 32 for Windows 11 x64](https://github.com/Ramiras88/Vorkiri/releases/tag/v0.1.0.32)** · [SHA-256 checksums](https://github.com/Ramiras88/Vorkiri/releases/download/v0.1.0.32/SHA256SUMS) · [Build information](#source-and-development)

Choose one installer. Both are unsigned. If you already have Owner, use the Owner installer to update it. From Beta 30, first install the same edition of [Beta 31](https://github.com/Ramiras88/Vorkiri/releases/tag/v0.1.0.31).

| What would you like to do? | Edition | What you need |
|---|---|---|
| [Connect to a server](#connect-to-a-server) | [Download Client](https://github.com/Ramiras88/Vorkiri/releases/download/v0.1.0.32/Vorkiri-Client-0.1.0.32-x64-Setup.exe) | An invitation from the owner |
| [Create a server](#set-up-a-server-from-windows) | [Download Owner](https://github.com/Ramiras88/Vorkiri/releases/download/v0.1.0.32/Vorkiri-Owner-0.1.0.32-x64-Setup.exe) | A new Ubuntu 24.04 x64 VPS with access to Docker Hub |

[FAQ](FAQ.md) · [Русский](README.md)

<details>
<summary>First launch</summary>

![First launch](docs/preview/home.png)

</details>

<details>
<summary>Connect with an invitation</summary>

![Connect with an invitation](docs/preview/join-invite.png)

</details>

<details>
<summary>Server setup in Owner</summary>

![Server setup in Owner](docs/preview/create-server.png)

</details>

[Owner guide](OWNER.md) · [Connection guide](GUEST.md) · [Changelog](CHANGELOG.md) · [Security](SECURITY.md)

Beta 32 requires outbound access to Docker Hub from the VPS. Third-party images are pulled by digest on the server, not shipped in the installer. The experimental wizard requires a compatible Windows x64 client and a matching `vorkiri-server.tar.gz` next to the executable. Use **Vorkiri Client** for invitations or **Vorkiri Owner** to include the server archive in the Windows installation. Both install the same app. Neither installer connects to your VPS. Building the client alone does not produce that archive. Use a new, dedicated VPS only. A normal installation is permanent, not a trial or an upgrade.

## Set up a server from Windows

The setup wizard uses Russian labels. If you already have a Friend invitation, skip to [Connect to a server](#connect-to-a-server).

Before you start, check the following:

- **Windows:** OpenSSH Client and direct access to the VPS. Use the provider-issued root password if supported, or `id_ed25519` without a passphrase prompt. The wizard does not use your SSH agent or SSH configuration.
- **VPS:** Ubuntu 24.04 x64 with a public IPv4 address, provider console access, systemd, Python 3 and `python3-cryptography`. Use an empty, running Docker engine with Compose v2, or a clean system where you separately authorize installation of the Ubuntu Docker and Compose packages. That option needs access to Ubuntu package repositories.
- **Capacity:** At least one vCPU and 4096 MiB free on the filesystems holding `/opt` and `/var/lib/docker`. Leave extra space for files and backups. The wizard checks both total RAM and currently available RAM (`MemAvailable`).
- **Connectivity:** Keep the SSH port accessible to you. The Vorkiri gateway needs TCP 18443. LiveKit needs TCP 7881 and UDP 7882. These ports must be free on the VPS and allowed by your provider's firewall. The wizard checks local port use, not external reachability.

| Plan | Total RAM (MiB) | Available RAM (MiB) |
| --- | ---: | ---: |
| Lite | 896 | 544 |
| Standard | 1408 | 1216 |

These are planning thresholds, not performance guarantees. The wizard tries Standard first, then Lite. If neither fits, it blocks installation.

1. Select **«Создать свой сервер»** (Create your own server). Enter the public IPv4 address and SSH port. Beta 32 defaults to password login, `root` and port `22`. Other usernames allow inspection only. Select **«Получить отпечаток»** (Get fingerprint).
2. Compare the entire ED25519 `SHA256:…` fingerprint with the provider panel or `ssh-keygen -lf /etc/ssh/ssh_host_ed25519_key.pub` in the provider console. Confirm only an exact match. For SSH key login or the previous Beta 31 build, select the method, click **«Далее»** and paste the fingerprint manually.
3. Click **«Проверить VPS»** (Check VPS). The wizard checks the host key again before authentication and inspects the server without installing anything. Stop if the key differs.
4. Open **«План установки»** (Installation plan). Review the address, resources and ports. If Docker is absent, package installation requires separate consent. Only if you agree, select **«Подтверждаю установку и публикацию трёх портов»** (Confirm installation and exposure of three ports), then click **«Установить на VPS»** (Install on VPS). Keep the client open.

Installation requires `root` over IPv4. If you chose password login, enter the password only in the separate Windows OpenSSH window. Cancel if that prompt does not appear. Expect a second prompt for installation. SSH key login does not ask for a password.

After successful setup with a root password, Beta 32 offers **«Как сменить пароль»** (instructions) or **«Позже»** (later) unless you opt out in the plan. Change the password outside Vorkiri in the provider console. Keep that console open until you verify the new password in a separate SSH session without a key or agent.

The wizard rechecks the VPS and verifies the archive on both machines. It creates the project in `/opt/vorkiri`, sets up two accounts and checks the first local backup before publishing the ports. Docker creates networks and port mappings. PostgreSQL and the application API stay internal. The client checks both accounts over mutual TLS (mTLS) and verifies shared channels. The wizard does not change the provider firewall, host SSH or host nginx settings.

## Save both codes before signing in

On **«Сервер готов»** (Server ready), save each code separately in a password manager. These are **reusable credentials for two different accounts**, not one-time links. The copy buttons disappear when you proceed to sign-in. Each copy replaces the previous clipboard contents. Check the success message and watch for clipboard history or sync.

1. **«Скопировать приглашение для друга»** copies the Friend invitation. Send only this code, privately, to one person. Anyone reusing it signs in to the same account.
2. **«Скопировать код владельца»** copies your Host code. Keep it private. Copy it last for your own sign-in.
3. Select **«Войти как владелец»** (Sign in as owner), check the address, then choose **«К вводу кода»** (Enter code). Paste the Host code into **«Код доступа»** (Access code) and click **«Войти»** (Sign in).

## Connect to a server

1. Copy the complete Friend invitation from the owner. In the Windows client, select **«Присоединиться по приглашению»** (Join by invitation), then **«Вставить»** (Paste, or Ctrl+V) and **«Продолжить»** (Continue). **«Использовать локальный профиль»** is an alternative for an existing local profile. No terminal or separate profile import is needed for this invitation.
2. The wizard saves the public server profile locally and shows its address. Confirm the address and port with the owner through another trusted channel. If they differ, click **«Назад»** (Back) and stop.
3. Click **«К вводу кода»**, paste **the same Friend invitation again** at sign-in and click **«Войти»**. The first paste imports the profile; the second signs you in. This flow skips automatic sign-in to a previously saved account.

To reopen a profile already on this PC, choose **«Подключить существующий сервер»** (Connect to an existing server), enter its 64-character hexadecimal profile ID, click **«Проверить профиль»** (Check profile), verify the address and select **«Открыть сервер»** (Open server). A profile ID is not a sign-in code. To switch servers, fully quit Vorkiri from the system tray and reopen it. Settings and history do not migrate automatically.

## Network and beta limits

The client connects directly by default. To use an existing SOCKS5 proxy for Vorkiri only, open **«Сеть»** (Network) at sign-in or in settings. Enter the IP, port and any required credentials, test and save, then quit from the tray and restart. A failed proxy does not trigger a direct fallback. Calls over SOCKS5 require a build with `ice-tcp`. The VPS wizard always uses direct SSH and mTLS connections, regardless of this setting.

- **After setup:** Test messages, a file and two-way audio on separate PCs. A successful connection check or a visible voice room does not prove that either person can hear the other.
- **Backups:** A permanent installation schedules daily local database and attachment backups with `vorkiri-backup.timer`. Check that new backups appear. Keep protected off-server copies and preserve certificates and personal keys separately. Verifying a backup is not a restore test.
- **API image updates:** A separate [administrator procedure](OWNER.md#обновление-api-без-переустановки) requires downtime, a trusted local image and space for new data volumes. A single-node Standard lab tested [two builds of the same version](tests/lab/server-setup/README.md#переход-между-двумя-сборками-api), with and without NATS support. Messages and attachments written on the second build survived switching back. The lab also verified rollback on startup failure and recovery after killing the updater. Updates between releases remain untested. Schema migrations are not supported.
- **Interrupted installation:** Do not immediately retry. Check `stages.log` and the `committed` marker in `/opt/vorkiri` via the provider console. Never remove the marker to force a reinstall. Ubuntu packages can remain after a failure.

The documented temporary VPS test covered Lite with Docker already installed and root SSH key access. It exercised both accounts, local backups and rollback. In a separate clean Ubuntu 24.04 VM, the setup protocol installed Docker and Compose, deployed Standard and verified both roles over mTLS before and after reboot. An accelerated timer created a second backup. A separate PostgreSQL restore matched ten tables and a test attachment.

In a second drill, both accounts signed in to an isolated API on restored data. Using retained device keys, the test client decrypted a history message, a 16 KiB attachment and a new reply. Server certificates were kept separately. A database backup cannot replace lost device keys. Separate password-only Ubuntu VMs covered the Beta 32 Windows OpenSSH wizard through plan review and the server installation protocol. This does not verify the entire Windows installer flow, Internet access, a full daily cycle or a two-PC call. See the [acceptance checklist](tests/lab/server-setup/README.md).

## Source and development

The [Windows client](apps/desktop), [client core](crates/sivryn-client-core), [server](crates/sivryn-server) and [setup scripts](packaging/server-setup) are separate components. Running the API alone does not provide a private server. A developer build needs Rust MSVC x64, MSVC Build Tools, Windows SDK, CMake, Ninja, Git Bash, the locked dependencies, compatible native libwebrtc and DeepFilterNet data. See the [Russian build instructions](README.md#сборка-для-разработчика) and [contributing guide](CONTRIBUTING.md). Some opt-in tests deploy services and expose ports. Never run all ignored tests together.

Vorkiri is an unofficial fork of Sivryn. The original project is the work of The Sivryn Contributors. Vorkiri is licensed under [GNU AGPL-3.0-or-later](LICENSE), without warranty. See [credits and component notices](NOTICE.md) and [security guidance](SECURITY.md). The [original Sivryn README](UPSTREAM.md) describes the upstream project, not Vorkiri setup.
