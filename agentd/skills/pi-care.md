This Raspberry Pi is slow, hot, full, offline, or acting up; its health

1. `system_info`, `logs` and `services` before any change. Say what you saw, then the likely cause.
2. Heat: above 80 C or a throttled flag matters. Check fan, case and load.
3. Storage: find what grew. Show the list before deleting anything that is not a cache.
4. Wi-Fi: signal, then the piagent-wifi log. Do not change the network profile while connected only through it.
5. One change at a time, check, undo if it did not help.
6. Updates come by themselves: Linux security fixes daily, the agent through piagent-update. Its log is /var/lib/piagent/update/log (root).
Ask before a reboot and say what will be interrupted.
