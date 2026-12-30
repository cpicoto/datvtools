# Security

## Reporting a problem

Please report security problems privately, not in a public issue. Use **Report a
vulnerability** on the repository's Security tab (GitHub private vulnerability reporting).
Say which program and version, the operating system, and how to reproduce it.

You should get a reply within a week. This is a volunteer amateur radio project with no paid
support.

## What counts

These programs read radio signals and files and write a transport stream to a file or a UDP
address. Problems worth reporting privately include:

- A crafted signal, IQ recording or transport stream that crashes a program or makes it read
  or write memory or files it should not.
- A program sending data to an address other than the one it was given, or listening on a
  non-loopback address without being asked to.
- A secret (such as a board pairing token) appearing in output or logs.

Only the latest release is supported.
