#!/bin/sh
set -eu

base=https://github.com/TavernMaster/x11-light-battery/releases/latest/download
bindir=${XDG_DATA_HOME:-"$HOME/.local/share"}/mouse-battery
binary=$bindir/x11-indicator
autostart=${XDG_CONFIG_HOME:-"$HOME/.config"}/autostart/mouse-battery.desktop
rule=/etc/udev/rules.d/71-x11-light-battery.rules
temporary=
restart=0

x11_usb_paths() {
    for path in /sys/class/hidraw/hidraw*; do
        [ -e "$path/device" ] || continue
        interface=$(dirname "$(readlink -f "$path/device")")
        usb=$(dirname "$interface")
        [ -r "$interface/bInterfaceNumber" ] && [ -r "$usb/idVendor" ] && [ -r "$usb/idProduct" ] || continue
        [ "$(cat "$interface/bInterfaceNumber")" = 02 ] && [ "$(cat "$usb/idVendor")" = 1d57 ] || continue
        case $(cat "$usb/idProduct") in fa55|fa60) printf '%s\n' "$path" ;; esac
    done
}

cleanup() {
    if [ -n "$temporary" ]; then
        if [ -f "$temporary/permissions" ]; then
            while read -r node identity group mode; do
                [ "$(stat -c '%t:%T:%i' "$node" 2>/dev/null || true)" = "$identity" ] || continue
                sudo chgrp "$group" "$node" && sudo chmod "$mode" "$node" || true
            done < "$temporary/permissions"
        fi
        rm -f -- "$temporary/x11-indicator" "$temporary/permissions" "$temporary/udev.rules"
        rmdir -- "$temporary"
        temporary=
    fi
    if [ "$restart" = 1 ]; then
        "$binary" </dev/null >/dev/null 2>&1 &
        restart=0
    fi
}

download() {
    printf '%s\n' 'Загрузка последнего релиза…'
    if command -v curl >/dev/null 2>&1; then
        curl -fLsS "$base/x11-indicator-linux-x86_64" -o "$temporary/x11-indicator" || return
    else
        wget -qO "$temporary/x11-indicator" "$base/x11-indicator-linux-x86_64" || return
    fi
    chmod 700 "$temporary/x11-indicator"
}

grant_test_access() {
    for path in $(x11_usb_paths); do
        node=/dev/${path##*/}
        if [ -r "$node" ] && [ -w "$node" ]; then continue; fi
        command -v sudo >/dev/null 2>&1 || { printf '%s\n' 'Для временного доступа к USB нужен sudo.'; return 1; }
        stat -c '%n %t:%T:%i %g %a' "$node" >> "$temporary/permissions" || return
        printf '%s\n' 'Временный доступ к USB на время теста.'
        sudo chgrp "$(id -g)" "$node" && sudo chmod g+rw "$node" || return
    done
}

refresh_devices() {
    sudo udevadm control --reload-rules || return
    for path in $(x11_usb_paths); do
        sudo udevadm trigger --action=add "$path" || return
    done
    sudo udevadm settle
}

install_usb_rule() {
    [ -f "$rule" ] && return 0
    command -v udevadm >/dev/null 2>&1 && command -v sudo >/dev/null 2>&1 || {
        printf '%s\n' 'Для настройки USB нужны udevadm и sudo.'; return 1;
    }
    cat > "$temporary/udev.rules" <<'RULE'
SUBSYSTEM=="hidraw", ATTRS{idVendor}=="1d57", ATTRS{idProduct}=="fa55", ENV{X11_LIGHT_BATTERY}="1"
SUBSYSTEM=="hidraw", ATTRS{idVendor}=="1d57", ATTRS{idProduct}=="fa60", ENV{X11_LIGHT_BATTERY}="1"
SUBSYSTEM=="hidraw", ENV{X11_LIGHT_BATTERY}=="1", ATTRS{bInterfaceNumber}=="02", TAG+="uaccess"
RULE
    printf '%s\n' 'Настройка доступа к X11 по USB.'
    sudo install -m 644 "$temporary/udev.rules" "$rule" || return
    if ! refresh_devices; then
        sudo rm -f -- "$rule"
        sudo udevadm control --reload-rules || true
        return 1
    fi
}

running() {
    for pid in $(pgrep -u "$(id -u)" -x x11-indicator 2>/dev/null || true); do
        [ "$(readlink "/proc/$pid/exe" 2>/dev/null || true)" != "$binary" ] || return 0
    done
    return 1
}

color_test() {
    download || return
    if [ -x "$binary" ] && running; then
        "$binary" --quit || return
        restart=1
    fi
    grant_test_access || return
    printf '%s\n' 'Пошевелите мышью и смотрите на подсветку.'
    "$temporary/x11-indicator" --test || return
    printf '%s\n' 'Если увидели пять цветов, выберите «Установить».'
}

install_app() {
    download || return
    install_usb_rule || return
    mkdir -p -- "$bindir" "$(dirname "$autostart")" || return
    install -m 755 "$temporary/x11-indicator" "$binary" || return
    escaped=$(printf '%s' "$binary" | sed 's/["\`$]/\\&/g; s/%/%%/g; s/\\/\\\\/g')
    if ! printf '[Desktop Entry]\nType=Application\nName=Mouse Battery\nExec="%s"\nTerminal=false\n' "$escaped" > "$autostart"; then
        rm -f -- "$binary" "$autostart"
        return 1
    fi
    "$binary" </dev/null >/dev/null 2>&1 &
    printf '%s\n' 'Mouse Battery установлена и добавлена в автозапуск.'
}

remove_app() {
    "$binary" --quit || return
    if [ -f "$rule" ]; then
        sudo rm -- "$rule" || return
        refresh_devices || printf '%s\n' 'Переподключите USB, чтобы обновить разрешения.'
    fi
    rm -f -- "$binary" "$autostart" || return
    rmdir -- "$bindir" 2>/dev/null || true
    printf '%s\n' 'Mouse Battery удалена.'
}

main() {
    if [ "$(uname -s)" != Linux ] || [ "$(uname -m)" != x86_64 ]; then
        printf '%s\n' 'Для этого релиза требуется Linux x86_64.' >&2
        exit 1
    fi
    while true; do
        if [ -x "$binary" ]; then action=Удалить; else action=Установить; fi
        printf '\nMouse Battery\n1. Тест цветов\n2. %s\n0. Выход\nВыберите пункт: ' "$action"
        IFS= read -r choice </dev/tty || exit
        case $choice in
            0|'') exit ;;
            1|2) ;;
            *) continue ;;
        esac
        temporary=$(mktemp -d "${TMPDIR:-/tmp}/mouse-battery.XXXXXXXX")
        case $choice:$action in
            1:*) color_test || printf '%s\n' 'Тест не завершён.' >&2 ;;
            2:Установить) install_app || printf '%s\n' 'Установка не завершена.' >&2 ;;
            2:Удалить) remove_app || printf '%s\n' 'Удаление не завершено.' >&2 ;;
        esac
        cleanup
    done
}

trap cleanup 0
trap 'exit 130' INT
trap 'exit 143' HUP TERM
main
