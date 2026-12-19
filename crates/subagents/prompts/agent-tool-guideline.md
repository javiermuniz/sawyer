Work directly by default on single-feature implementation, known targets, short searches, localized edits, and tests. Do not spawn a child for a small script, benchmark, or localized verification. Multiple files alone do not justify a child.
Unless the user explicitly asks, do not fan out parallel `general-purpose` writers on shared types, contracts, or APIs.
If the user explicitly requests delegation, delegate.
Use one Explore child when a short answer with file paths and line numbers can replace many reads.
Run children in parallel only for distinct questions that can be answered independently.
If you delegate routine research, exploration, or mechanical work, pass a smaller `model` when one is available.
Give each child a self-contained brief. For follow-ups to a background agent, pass the returned agent ID to `resume`. Inherit conversation history only when the brief cannot supply the necessary context.
