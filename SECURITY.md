# Security Policy

## Supported Versions

This policy covers the maintained tools of this repository: Agentty Harness and its
router, Agentty Sync, Agentty Vision and its GitHub Action, Testty, Agentty Usage, and
Agentty Release, with their libraries and the Harness's Python client.

Security fixes are developed on the `main` branch and released for the latest stable
version. A tool without a release gets them on `main`. Older releases do not receive
security updates; users should upgrade to the latest release before reporting a
vulnerability that may already have been fixed.

| Version                           | Supported |
| --------------------------------- | --------- |
| `main` branch                     | Yes       |
| Latest stable release of a tool   | Yes       |
| Older stable releases             | No        |
| Development feature PRs           | No        |
| Agentty terminal app, any version | No        |

The Agentty terminal app (the `agentty` command and package) is deprecated: v0.26.0 is
its last release, and it gets no more fixes, not even for security vulnerabilities.
Published advisories about it stay available.

## Reporting a Vulnerability

Report suspected vulnerabilities through
[GitHub's private vulnerability reporting](https://github.com/agentty-xyz/agentty/security/advisories/new).
Do not open a public issue, discussion, or pull request for an undisclosed security
vulnerability.

A security vulnerability is behavior that compromises the confidentiality, integrity, or
availability of a tool, or of the repositories and records it works on. Examples
include:

- a Harness tool call that gets past an enforced sandbox, or reaches files or network
  that no grant or approval covers;
- access to a Sync project, its records, or its tokens without the right to them;
- pull request content that makes Vision run code or disclose data it must not;
- exposing credentials, tokens, prompts, file contents, or model-provider data;
- untrusted repository, model, or terminal content that causes command injection or code
  execution; and
- compromising the installation, build, or release process of a tool.

Reports about a third-party model or service should normally be sent to that provider.
Report them here when a tool's integration exposes data, expands privileges, or
otherwise contributes to the vulnerability. Publicly known dependency vulnerabilities
without an impact specific to a tool and ordinary correctness bugs should use the public
issue tracker instead.

Include as much of the following information as possible:

- the affected tool and version, operating system, installation method, and model
  provider;
- a description of the vulnerability and its potential impact;
- reproducible steps or a minimal proof of concept;
- relevant logs, configuration, or screenshots with secrets removed; and
- any known mitigations or suggested fixes.

## Response and Disclosure Process

Maintainers will:

1. acknowledge the report within 3 business days;
1. provide an initial assessment within 7 business days;
1. send a status update at least every 14 calendar days while remediation is in
   progress; and
1. coordinate public disclosure, normally within 90 calendar days of the initial report.

The disclosure timeline may be shortened when a fix is available, the vulnerability is
already public, or active exploitation is suspected. It may be extended by agreement
with the reporter when remediation or downstream coordination requires more time.

Maintainers will validate the report, determine its severity and affected versions,
develop and test a fix privately, and publish a patched release, or land the fix on
`main` for a tool without a release. When appropriate, the project will also publish a
GitHub security advisory, request a CVE, credit the reporter if desired, and document
mitigations. Please keep vulnerability details confidential until coordinated disclosure
or until the 90-day timeline has elapsed.

## Safe Harbor

The project will not pursue legal action against good-faith security research that
follows this policy. Researchers must avoid privacy violations, data destruction,
service disruption, social engineering, and testing against data or systems they do not
own or have permission to use. Access only the data needed to demonstrate the
vulnerability, do not retain or disclose it, and allow a reasonable opportunity to
remediate the issue before disclosure.
