# macOS privileged helper

Flash, Reconfigure and Doctor need root to open `/dev/diskN`. The app runs its bundled
`Contents/MacOS/burnstick` CLI for this work.

## Current protection

The updater installs `Burnstick.app` as the current user, so that user (and malware that runs as
that user) can replace the bundled CLI. The app therefore never runs the bundled file as root.

1. `src/privileged.rs` asks for administrator rights and starts `/bin/bash`, which System Integrity
   Protection protects.
2. `run-verified-helper.sh` copies the CLI to a new directory in `/private/var/root`.
3. `codesign` checks that copy against `helper.requirement`: Developer ID, identifier `burnstick` and
   Team ID `3HAUJ9AR87`.
4. The script runs the copy with a clean environment, then deletes it.

Only root can change the copy, so a swap between the check and the launch has no effect.
The release workflow checks each signed helper against the same requirement.

Local builds without the release signature cannot use the elevated path. Run the CLI with `sudo`.

## What remains: `SMAppService`

The elevation prompt still uses `AuthorizationExecuteWithPrivileges`, which Apple deprecated. Root
also cannot tell which app asked. A launch daemon that accepts XPC calls fixes both.
`dev.dynacom.burnstick.helper.plist` is the launchd job for that daemon. It is **not** in the app
bundle yet, because the daemon does not exist.

To finish the migration:

1. Add a daemon that accepts only Flash, Reconfigure and Doctor requests over XPC. Call
   `xpc_connection_set_peer_code_signing_requirement` with the identifier `dev.dynacom.burnstick` and
   the same Team ID before it accepts a message.
2. Copy the plist to `Contents/Library/LaunchDaemons/` before the app is signed.
3. Register it with `SMAppService.daemon(plistName:)`. This needs macOS 13, so raise
   `LSMinimumSystemVersion` from 12.0 or keep the current path for macOS 12.
4. Test it on a Mac with a signed and notarised build. The user must approve the daemon once in
   System Settings > General > Login Items.

The existing Developer ID certificate is enough. `SMAppService` needs no provisioning profile and no
restricted entitlement.
