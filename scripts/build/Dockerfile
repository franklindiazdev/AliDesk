# What AliDesk is built in, once for all its systems: Rocky Linux 9, the oldest of them, as what is built against a glibc
# runs with that one (2.34 here) and with newer ones. scripts/build.sh makes this image and uses it. All that is
# downloaded is either signed (the packages of Rocky, and those of EPEL) or the file it is said to be here. It is of the
# machine it is made on, x86_64 or aarch64 (`uname -m`), and what is built in it is for that one: but for what is at the
# end, which is only made if it is asked for, to build on a x86_64 machine for aarch64 ones
FROM rockylinux/rockylinux:9@sha256:bb5755f96bec05ff26165e779ec843d7167544be9e50770508f307019a6d05c4 AS native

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
# (A linker that looks at all that a library takes, as it links a program with that FFmpeg, is to find this libva too.
# The one that Rust uses for aarch64 is of those, and is told here where it is; for x86_64 it has its own, which is not)
ENV CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=-Wl,-rpath-link,/opt/libva/lib"

# The Rust that AliDesk is written for, whatever the one of Rocky is by then: each of its parts, by its sum, as rustup
# would take from the same place both a part and the sum that it is to have
ENV PATH=/opt/rust/bin:/usr/local/bin:/usr/bin:/usr/sbin
RUN cd /tmp && from=https://static.rust-lang.org/dist/2026-04-16 && machine=$(uname -m) \
    && case $machine in \
        x86_64) rustc=8426a3d170a5879f5682f5fbdd024a1779b3951e7baba685af2d6dc32a6dfc15 \
            cargo=e74edd2cf7d0f1f1383b4f00eb90c843750bc489e2ccf7214e6476678a907425 \
            library=047ea7098803d3500fa1072e9cee5392697e21525559e4458128a2bf874aa382 ;; \
        aarch64) rustc=0fe3689eeaed603e5ef24572d11597d3edadaefd2cb181674ad621260f2501d2 \
            cargo=7c070aeba9bbf12073646995a03f36c346bb5f541d0078ba6d9dc2a7adaaf6af \
            library=3a21b271b1ff973b94d69b25e7a39992f9fbcae1ab6d9475844a23e6ad3908ac ;; \
        *) echo "AliDesk is built on x86_64 and on aarch64, and not on $machine" >&2; exit 1 ;; \
    esac \
    && source_of rustc $from/rustc-1.95.0-$machine-unknown-linux-gnu.tar.xz $rustc \
    && source_of cargo $from/cargo-1.95.0-$machine-unknown-linux-gnu.tar.xz $cargo \
    && source_of its-library $from/rust-std-1.95.0-$machine-unknown-linux-gnu.tar.xz $library \
    && source_of its-library-in-a-page $from/rust-std-1.95.0-wasm32-unknown-unknown.tar.xz \
        5587b89ff69623d09e476439d44a24453b4e4ea3d5e0b53a5c0a935151ff3fd1 \
    && for part in rustc cargo its-library its-library-in-a-page; do \
        $part/install.sh --prefix=/opt/rust --disable-ldconfig && rm -rf $part || exit 1; done

# What builds the page: Trunk, and the two it would download by itself, with nobody to look at what comes. wasm-bindgen
# has to be of the version that Cargo.lock has, and wasm-opt of the one Trunk asks for: with another the page is not built
RUN cd /tmp && machine=$(uname -m) \
    && case $machine in \
        x86_64) trunk=a67f4054b249fe9acc5fabc25de1aebf19783aca3ad6ff64bf34d7da44d0ea20 \
            bindgen=82d12bb940e2d4e72e0d5605387fc1b8ca179044e012b620f0ce4e7440e8320e \
            binaryen=e959f2170af4c20c552e9de3a0253704d6a9d2766e8fdb88e4d6ac4bae9388fe ;; \
        aarch64) trunk=e8e2a2bb423ce6702ab9f4f02f8c9ae99d790f0301f7634e986b2dd8706019cc \
            bindgen=2ed4351c35dd9440308bbb02767d47ea278efe851a52465300f3c94f5b6c2a87 \
            binaryen=4b6bd61ba6cd3b18c993b4657d93426c782f9b91b74be0d38018cd8be1319376 ;; \
        *) echo "AliDesk is built on x86_64 and on aarch64, and not on $machine" >&2; exit 1 ;; \
    esac \
    && curl -fsSL --retry 3 -o trunk.tar.gz \
        https://github.com/trunk-rs/trunk/releases/download/v0.21.14/trunk-$machine-unknown-linux-musl.tar.gz \
    && echo "$trunk  trunk.tar.gz" | sha256sum -c --quiet \
    && tar -xzf trunk.tar.gz -C /usr/local/bin trunk && rm trunk.tar.gz \
    && source_of wasm-bindgen \
        https://github.com/wasm-bindgen/wasm-bindgen/releases/download/0.2.129/wasm-bindgen-0.2.129-$machine-unknown-linux-musl.tar.gz \
        $bindgen \
    && source_of binaryen \
        https://github.com/WebAssembly/binaryen/releases/download/version_123/binaryen-version_123-$machine-linux.tar.gz \
        $binaryen \
    && install -m 755 wasm-bindgen/wasm-bindgen binaryen/bin/wasm-opt /usr/local/bin && rm -rf wasm-bindgen binaryen

# What the module of SELinux (packaging/selinux) is compiled with: the policy of this Rocky, whose parts it names
RUN dnf -q -y install --setopt=install_weak_deps=False selinux-policy-devel && dnf clean all

# What packs what was built: the .deb of Ubuntu, with the dpkg of EPEL, and the .rpm of this system
RUN dnf -q -y install --setopt=install_weak_deps=False dpkg rpm-build systemd-rpm-macros && dnf clean all


# What the image has besides, if it is this one that is asked for (`docker build --target for-aarch64`, as
# scripts/build.sh does with ARCH=arm64), to build on a x86_64 machine for aarch64 ones. All of the above stays, for what
# is run as the rest is built, and for the page. Nothing that is built for them is run here
FROM native AS for-aarch64

# Clang, which builds for any kind of machine (the gcc that EPEL has for that one is for kernels alone), and the linker
# and the other tools of binutils for it, which are named aarch64-linux-gnu-*. And what is built against, in the folder
# that linker looks in: the libraries of the Rocky of those machines, the same ones as above, with its glibc and what
# its gcc gives to every program. They are only put there: what their packages would run is for that kind of machine
ARG ROOT=/usr/aarch64-linux-gnu/sys-root
RUN dnf -q -y install --setopt=install_weak_deps=False clang binutils-aarch64-linux-gnu \
    && dnf -q -y --forcearch aarch64 --installroot $ROOT --releasever 9 --setopt=tsflags=noscripts \
        --setopt=install_weak_deps=False install \
        glibc-devel gcc libstdc++-devel libdrm-devel libxkbcommon-devel pam-devel \
        expat-devel libffi-devel wayland-protocols-devel xorg-x11-proto-devel \
        xorg-x11-xtrans-devel libX11-devel libXau-devel libXfont2-devel libxcvt-devel libxkbfile-devel \
        libxshmfence-devel pixman-devel libepoxy-devel mesa-libgbm-devel mesa-libEGL-devel mesa-libGL-devel \
        openssl-devel \
    && rm -rf $ROOT/var/cache/dnf && dnf clean all

# Under names of that kind too: the compiler, told what it builds for and where all of that is (and with -B, to take
# that linker whatever the name it is given for those machines), and a pkg-config that looks in that folder alone,
# besides where it is told to. What it finds there says to be in /usr, which is the one of that folder; what was built
# here is where it says. (The pkg-config of Rocky is not told of that folder: at times it puts it before what it says,
# and at times it does not.) And what tells Meson of them all: `--cross-file aarch64`
RUN cd /usr/local/bin \
    && for is in clang clang++; do \
        printf '#!/bin/sh\nexec %s --target=aarch64-linux-gnu --sysroot=%s -B/usr/aarch64-linux-gnu/bin "$@"\n' \
            $is $ROOT >aarch64-linux-gnu-$is || exit 1; done \
    && printf '%s\n' '#!/bin/sh' "export PKG_CONFIG_LIBDIR=$ROOT/usr/lib64/pkgconfig:$ROOT/usr/share/pkgconfig" \
        'said=$(pkg-config "$@") || exit' \
        "printf '%s\\n' \"\$said\" | sed 's|-\\([IL]\\)/usr/|-\\1$ROOT/usr/|g'" >aarch64-linux-gnu-pkg-config \
    && chmod 755 aarch64-linux-gnu-clang aarch64-linux-gnu-clang++ aarch64-linux-gnu-pkg-config \
    && mkdir -p /usr/local/share/meson/cross \
    && printf '%s\n' '[binaries]' "c = 'aarch64-linux-gnu-clang'" "cpp = 'aarch64-linux-gnu-clang++'" \
        "ar = 'aarch64-linux-gnu-ar'" "strip = 'aarch64-linux-gnu-strip'" \
        "pkgconfig = 'aarch64-linux-gnu-pkg-config'" '[host_machine]' "system = 'linux'" "cpu_family = 'aarch64'" \
        "cpu = 'aarch64'" "endian = 'little'" >/usr/local/share/meson/cross/aarch64

# The libva of above, built for those machines, in the place of the one for this: no program for this one takes it here
RUN cd /tmp && source_of libva https://github.com/intel/libva/archive/refs/tags/2.14.0.tar.gz \
        f21152a2170edda9d1c4dd463d52eaf62b553e83e553c0a946654523cca86d5e \
    && meson setup libva/out libva --cross-file aarch64 --prefix=/opt/libva --libdir=lib -Dwith_x11=no -Dwith_glx=no \
        -Dwith_wayland=no \
    && ninja -C libva/out install && rm -rf libva

# The library of Rust for those machines, which is all its compiler lacks to build for them. Cargo does so here unless
# it is told another kind, with the compiler and the tools above, which are also the ones of the crates that build C.
# FOR is what tells the scripts that are run in this image what it builds for
RUN cd /tmp && source_of its-library \
        https://static.rust-lang.org/dist/2026-04-16/rust-std-1.95.0-aarch64-unknown-linux-gnu.tar.xz \
        3a21b271b1ff973b94d69b25e7a39992f9fbcae1ab6d9475844a23e6ad3908ac \
    && its-library/install.sh --prefix=/opt/rust --disable-ldconfig && rm -rf its-library
ENV FOR=aarch64 \
    CARGO_BUILD_TARGET=aarch64-unknown-linux-gnu \
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-clang \
    CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-clang \
    CXX_aarch64_unknown_linux_gnu=aarch64-linux-gnu-clang++ \
    AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar \
    PKG_CONFIG_aarch64_unknown_linux_gnu=aarch64-linux-gnu-pkg-config \
    BINDGEN_EXTRA_CLANG_ARGS_aarch64_unknown_linux_gnu=--sysroot=$ROOT

# (the image, if that one was not asked for, is the one of this kind of machine)
FROM native
