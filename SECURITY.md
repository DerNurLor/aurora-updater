# Security Policy

Aurora is experimental system-management software.

## Security considerations

- Never run the graphical interface as root.
- Review AUR PKGBUILDs and package installation scripts.
- Do not publish passwords, tokens, private keys, or logs
  containing sensitive system information.
- Review all privileged code before deployment.

The current lifetime authorization implementation uses a
private PTY and sudo timestamp refresh.

This mechanism is not a security sandbox for untrusted
AUR builds. Processes sharing the authenticated terminal
may be able to use existing sudo permissions.

The fully isolated privilege broker remains a future goal.

## Reporting vulnerabilities

Use private vulnerability reporting on GitHub if enabled.
Avoid posting working exploits or sensitive credentials
in public issues.

Provide the affected version, environment, reproduction
steps, and expected versus actual behavior.
