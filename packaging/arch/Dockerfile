FROM archlinux:base-devel

ARG BUILDER_UID=1000
RUN pacman -Syu --noconfirm \
    && useradd --create-home --uid "$BUILDER_UID" builder \
    && printf 'builder ALL=(root) NOPASSWD: /usr/bin/pacman\n' > /etc/sudoers.d/builder \
    && chmod 0440 /etc/sudoers.d/builder

USER builder
WORKDIR /build
