# Sawyer governance

The project owner is [@javiermuniz](https://github.com/javiermuniz). The owner appoints maintainers, resolves disputes, approves releases, and assigns incident response. Maintainers triage issues and review changes. Contributors can propose changes in public issues. Use [private reporting](SECURITY.md) for vulnerabilities.

For disputed changes, record the options and compatibility risks in the pull request. Seek agreement before merge. If reviewers disagree, the owner records the decision and reasons. Exclude confidential material.

## Merge policy

Use a pull request for each change. Before merging, review the final diff and require all applicable checks to pass on the latest commit.

- While the project has one code owner, that owner can merge their own pull requests after the checks pass. Other authors still need the owner's approval.
- When a second code owner joins, each pull request needs approval from a code owner other than the author. If the commit changes, repeat the review and checks.

Protect `main` and release tags against direct updates, force pushes, and deletion. A merge does not authorize publication. Only designated publishers may create release tags. Keep release approval and signing controls separate from code review.

## Versions

- `dev-<full-commit>` is a development snapshot. It is not an update target for stable installations.
- `v0.Y.Z` is stable. Use patches for compatible fixes. Describe breaking changes and migration steps before a minor release.
- Reserve `1.0` for a documented compatibility commitment to CLI options, protocols, and stored data.

Never replace published assets. Issue a new version for corrections. See the [security policy](SECURITY.md) for support limits.
