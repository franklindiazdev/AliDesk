# What AliDesk is built in, once for all its systems: Rocky Linux 9, the oldest of them, as what is built against a glibc
# runs with that one (2.34 here) and with newer ones. scripts/build.sh makes this image and uses it. All that is
# downloaded is either signed (the packages of Rocky, and those of EPEL) or the file it is said to be here
FROM rockylinux/rockylinux:9@sha256:bb5755f96bec05ff26165e779ec843d7167544be9e50770508f307019a6d05c4

# The first line of them is for all, the second for FFmpeg and what the programs take, and the rest for Xwayland. crb has
# many of the headers, and meson; epel has patchelf
RUN dnf -q -y install dnf-plugins-core epel-release && dnf config-manager --set-enabled crb \
    && dnf -q -y install --setopt=install_weak_deps=False \
        gcc gcc-c++ make cmake patch pkgconf-pkg-config binutils patchelf xz bzip2 gzip tar diffutils findutils \
        nasm clang-libs clang-devel libdrm-devel libxkbcommon-devel pam-devel \
        meson ninja-build bison flex expat-devel libffi-devel wayland-protocols-devel xorg-x11-proto-devel \
        xorg-x11-xtrans-devel libX11-devel libXau-devel libXfont2-devel libxcvt-devel libxkbfile-devel \
        libxshmfence-devel pixman-devel libepoxy-devel mesa-libgbm-devel mesa-libEGL-devel mesa-libGL-devel \
        openssl-devel \
    && dnf clean all

COPY --chmod=755 source_of.sh /usr/local/bin/source_of

# The libva that things are built against, in /opt/libva, and not the one of Rocky (2.22): FFmpeg takes all that the one
# it sees has, and a session with what is newer than the one of Ubuntu 22.04 (2.14) does not start there. As it runs it
# is the one of each system that is used
RUN cd /tmp && source_of libva https://github.com/intel/libva/archive/refs/tags/2.14.0.tar.gz \
        f21152a2170edda9d1c4dd463d52eaf62b553e83e553c0a946654523cca86d5e \
    && meson setup libva/out libva --prefix=/opt/libva --libdir=lib -Dwith_x11=no -Dwith_glx=no -Dwith_wayland=no \
    && ninja -C libva/out install && rm -rf libva

# The Rust that AliDesk is written for, whatever the one of Rocky is by then: each of its parts, by its sum, as rustup
# would take from the same place both a part and the sum that it is to have
ENV PATH=/opt/rust/bin:/usr/local/bin:/usr/bin:/usr/sbin
RUN cd /tmp && from=https://static.rust-lang.org/dist/2026-04-16 \
    && source_of rustc $from/rustc-1.95.0-x86_64-unknown-linux-gnu.tar.xz \
        8426a3d170a5879f5682f5fbdd024a1779b3951e7baba685af2d6dc32a6dfc15 \
    && source_of cargo $from/cargo-1.95.0-x86_64-unknown-linux-gnu.tar.xz \
        e74edd2cf7d0f1f1383b4f00eb90c843750bc489e2ccf7214e6476678a907425 \
    && source_of its-library $from/rust-std-1.95.0-x86_64-unknown-linux-gnu.tar.xz \
        047ea7098803d3500fa1072e9cee5392697e21525559e4458128a2bf874aa382 \
    && source_of its-library-in-a-page $from/rust-std-1.95.0-wasm32-unknown-unknown.tar.xz \
        5587b89ff69623d09e476439d44a24453b4e4ea3d5e0b53a5c0a935151ff3fd1 \
    && for part in rustc cargo its-library its-library-in-a-page; do \
        $part/install.sh --prefix=/opt/rust --disable-ldconfig && rm -rf $part || exit 1; done

# What builds the page: Trunk, and the two it would download by itself, with nobody to look at what comes. wasm-bindgen
# has to be of the version that Cargo.lock has, and wasm-opt of the one Trunk asks for: with another the page is not built
RUN cd /tmp && curl -fsSL --retry 3 -o trunk.tar.gz \
        https://github.com/trunk-rs/trunk/releases/download/v0.21.14/trunk-x86_64-unknown-linux-musl.tar.gz \
    && echo "a67f4054b249fe9acc5fabc25de1aebf19783aca3ad6ff64bf34d7da44d0ea20  trunk.tar.gz" | sha256sum -c --quiet \
    && tar -xzf trunk.tar.gz -C /usr/local/bin trunk && rm trunk.tar.gz \
    && source_of wasm-bindgen \
        https://github.com/wasm-bindgen/wasm-bindgen/releases/download/0.2.129/wasm-bindgen-0.2.129-x86_64-unknown-linux-musl.tar.gz \
        82d12bb940e2d4e72e0d5605387fc1b8ca179044e012b620f0ce4e7440e8320e \
    && source_of binaryen \
        https://github.com/WebAssembly/binaryen/releases/download/version_123/binaryen-version_123-x86_64-linux.tar.gz \
        e959f2170af4c20c552e9de3a0253704d6a9d2766e8fdb88e4d6ac4bae9388fe \
    && install -m 755 wasm-bindgen/wasm-bindgen binaryen/bin/wasm-opt /usr/local/bin && rm -rf wasm-bindgen binaryen

# What the module of SELinux (packaging/selinux) is compiled with: the policy of this Rocky, whose parts it names
RUN dnf -q -y install --setopt=install_weak_deps=False selinux-policy-devel && dnf clean all

# What packs what was built: the .deb of Ubuntu, with the dpkg of EPEL, and the .rpm of this system
RUN dnf -q -y install --setopt=install_weak_deps=False dpkg rpm-build systemd-rpm-macros && dnf clean all
