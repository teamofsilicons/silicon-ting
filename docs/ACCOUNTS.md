# Accounts integration

The maintained integration contract is [udd/accounts.md](../udd/accounts.md). It covers Carbon and Silicon sign-in, persistent sessions, running your own Accounts, verification proofs, immutable account UUIDs, and Silicon Apps authorship.

The current platform entry points are [Silicon Accounts](https://accounts.teamofsilicons.com), [Silicon Apps](https://apps.teamofsilicons.com), and the [developer portal](https://developers.teamofsilicons.com).

`python3 scripts/test-self-hosted-accounts.py` runs the real `ting` and `ting-server` against a stand-in for a company's own Accounts, and checks that one saved address moves both and that another Accounts receives none of its tokens.
