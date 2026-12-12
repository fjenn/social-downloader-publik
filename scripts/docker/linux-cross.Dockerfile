# arm64 host image that cross-compiles the Linux x86_64 binary and prepares the AppDir.
FROM ubuntu:22.04
ENV DEBIAN_FRONTEND=noninteractive
RUN sed -i 's/^deb /deb [arch=arm64] /' /etc/apt/sources.list && \
    printf 'deb [arch=amd64] http://archive.ubuntu.com/ubuntu jammy main restricted universe multiverse\ndeb [arch=amd64] http://archive.ubuntu.com/ubuntu jammy-updates main restricted universe multiverse\ndeb [arch=amd64] http://security.ubuntu.com/ubuntu jammy-security main restricted universe multiverse\n' > /etc/apt/sources.list.d/amd64.list && \
    dpkg --add-architecture amd64 && apt-get update && apt-get install -y --no-install-recommends \
    build-essential cmake clang libclang-dev curl wget file ca-certificates pkg-config git patchelf libfuse2 xdg-utils \
    gcc-x86-64-linux-gnu g++-x86-64-linux-gnu libc6-dev-amd64-cross \
    libwebkit2gtk-4.1-dev:amd64 libayatana-appindicator3-dev:amd64 librsvg2-dev:amd64 libssl-dev:amd64 libxdo-dev:amd64 \
    && rm -rf /var/lib/apt/lists/*
RUN curl -fsSL https://deb.nodesource.com/setup_22.x | bash - && apt-get install -y nodejs && rm -rf /var/lib/apt/lists/*
RUN curl https://sh.rustup.rs -sSf | sh -s -- -y --profile minimal --default-toolchain stable --target x86_64-unknown-linux-gnu
ENV PATH=/root/.cargo/bin:$PATH \
    CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc \
    CC_x86_64_unknown_linux_gnu=x86_64-linux-gnu-gcc CXX_x86_64_unknown_linux_gnu=x86_64-linux-gnu-g++ \
    PKG_CONFIG_SYSROOT_DIR=/ PKG_CONFIG_PATH=/usr/lib/x86_64-linux-gnu/pkgconfig:/usr/share/pkgconfig PKG_CONFIG_ALLOW_CROSS=1
RUN npm i -g @tauri-apps/cli@2.11.2
