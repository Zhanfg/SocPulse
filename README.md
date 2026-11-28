# SocPulse

Independent Rust-based Android/Linux energy management research. Version 0.1.0-alpha.1.

M0 is read-only: CPU policy discovery, conservative frequency-cap planning and aggregate CPU utilization. No root requirement, no writes to kernel nodes, no installable module. Uses documented Linux interfaces, not third-party module source or assets. The design was informed by prior research, not a formally personnel-isolated clean-room process.

`cargo test --locked`, `cargo run --locked -- load`, `cargo run --locked -- probe 70`.

CI tests the host build and cross-compiles an Android ARM64 executable with NDK. The artifact is a diagnostic CLI, not a flashable module. Device compatibility and energy savings remain unverified.

Next: per-policy counters, transactional actuation with fixtures, event-driven monitoring, GPU/thermal feedback, Android-specific adapters, optional BPF and packaging. Never bypass hardware thermal protection.

License selection is pending owner confirmation; no third-party redistribution license is granted by this README.

M1 adds a durable single-operation transaction protocol for simulated actuators. It requires an exclusive owner of a private journal directory; real sysfs is not an atomic CAS interface. Prepared-but-unconfirmed operations are not automatically reversed. No real hardware writes are enabled.
