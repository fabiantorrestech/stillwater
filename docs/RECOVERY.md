# Recovery

Read this before your first nuclear-mode session, and keep it somewhere you can reach from another device.

## Admin rights are not back after nuclear mode should have ended

1. **Wait 5 minutes.** `stillwater-failsafe.timer` runs every 5 minutes and removes an expired gate. The gate is also ignored on its own once its time has passed, so `sudo` normally works again at the minute it ended.
2. **Check the time on the computer.** The gate compares against the system clock. If the clock is wrong, see the live-USB steps below.
3. **Use the friend password:** `stillwaterctl nuclear release`.
4. **Reboot.** Nothing about the gate depends on running processes.

## Live USB (always works)

1. Boot the Linux Mint installer USB and choose *Try Linux Mint*.
2. Open the file manager and mount your system disk. It appears under `/media/mint/…`; called `ROOT` below.
3. In a terminal:

   ```sh
   sudo rm -f ROOT/var/lib/stillwater-gate/until
   # Remove the gate from PAM completely (optional):
   sudo sed -i '/stillwater-gate/d; /admin-gate/d' ROOT/etc/pam.d/sudo ROOT/etc/pam.d/sudo-i ROOT/etc/pam.d/su ROOT/etc/pam.d/su-l
   sudo rm -f ROOT/etc/pam.d/polkit-1      # only if it starts with "Created by Stillwater"
   # Bring back GRUB recovery entries if you turned them off:
   sudo rm -f ROOT/etc/default/grub.d/99-stillwater.cfg
   ```

4. Reboot into your system. If you removed the GRUB drop-in, run `sudo update-grub`.

If your disk is encrypted, unlock it first in the file manager. It asks for the passphrase.

## Stillwater blocks something it should not, and its lock is closed

That is the point of a lock. Wait for it, or use the friend password. To remove Stillwater completely in an emergency (needs `sudo`, so not during nuclear mode):

```sh
sudo systemctl disable --now stillwater-watch stillwater-vision stillwaterd
sudo /usr/local/sbin/stillwaterd --owner-uid 0 --remove-system-config --stderr
sudo sed -i '/^# BEGIN stillwater/,/^# END stillwater$/d' /etc/hosts
```

`--remove-system-config` removes the browser policies, the firewall table, the DNS drop-in, the PAM gate and the GRUB drop-in.

## The daemon will not start ("refusing to start rather than lift blocks")

`/var/lib/stillwater/state.json` is unreadable. Look at `journalctl -u stillwaterd -n 50`. Moving the file away (`sudo mv /var/lib/stillwater/state.json /root/`) starts Stillwater with no blocks.
