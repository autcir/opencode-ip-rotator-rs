# Security

## Reporting a vulnerability

Report security vulnerabilities through GitHub Private Vulnerability Reporting
(on the repository page, "Report a vulnerability"). Do not disclose the issue
publicly until it has been triaged.

## Scope

This project is a local proxy. It does not store API keys, passwords or
secrets: configuration is read from environment variables and usage metrics are
kept in a local SQLite database. Credentials such as `ROTATOR_TOKEN` should be
treated as secrets and never committed.

## Supported versions

Only the latest release is supported. Upgrade when a new tag is published.
