# SocPulse

Independent Rust-based Android/Linux energy management research. Version 0.1.0-alpha.1.

M0 is read-only: CPU policy discovery, conservative frequency-cap planning and aggregate CPU utilization. No root requirement, no writes to kernel nodes, no installable module. Uses documented Linux interfaces, not third-party module source or assets. The design was informed by prior research, not a formally personnel-isolated clean-room process.

`cargo test --locked`, `cargo run --locked -- load`, `cargo run --locked -- probe 70`.

CI tests the host build and cross-compiles an Android ARM64 executable with NDK. The artifact is a diagnostic CLI, not a flashable module. Device compatibility and energy savings remain unverified.

Next: per-policy counters, transactional actuation with fixtures, event-driven monitoring, GPU/thermal feedback, Android-specific adapters, optional BPF and packaging. Never bypass hardware thermal protection.

License selection is pending owner confirmation; no third-party redistribution license is granted by this README.

M1 adds a durable single-operation transaction protocol for simulated actuators. It requires an exclusive owner of a private journal directory; real sysfs is not an atomic CAS interface. Prepared-but-unconfirmed operations are not automatically reversed. No real hardware writes are enabled.

M2 introduces a blocking epoll reactor with one-shot monotonic timerfd and coalescing eventfd notifications on x86_64 and AArch64 Linux/Android. `socpulse watch 10` exercises adaptive read-only sampling. Journal opening requires a trusted mode-0700 directory, a kernel boot ID, and an exclusive standard-library OS file lock. Cross-boot records are preserved for manual investigation, never replayed. No live kernel writes or device compatibility claims. Real sysfs cannot provide the atomic CAS required by the fixture contract.

M3 foundation: `socpulse inspect` reports per-policy time-weighted CPU utilization and explicit KGSL telemetry where available. The standalone advisory engine uses immediate release and delayed restriction with three-second dwell; unknown thermal state defers to vendor policy. It is not connected to a hardware actuator or real thermal observer. No GPU caps are written, and non-KGSL backends remain unimplemented.
