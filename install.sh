#!/bin/sh
set -eu

base=https://github.com/TavernMaster/x11-light-battery/releases/latest/download
bindir=${XDG_DATA_HOME:-"$HOME/.local/share"}/mouse-battery
binary=$bindir/x11-indicator
autostart=${XDG_CONFIG_HOME:-"$HOME/.config"}/autostart/mouse-battery.desktop
rule=/etc/udev/rules.d/71-x11-light-battery.rules
temporary=
restart=0
tty_mode=

mouse_usb_paths() {
    for path in /sys/class/hidraw/hidraw*; do
        [ -e "$path/device" ] || continue
        interface=$(dirname "$(readlink -f "$path/device")")
        usb=$(dirname "$interface")
        [ -r "$interface/bInterfaceNumber" ] && [ -r "$usb/idVendor" ] && [ -r "$usb/idProduct" ] || continue
        [ "$(cat "$interface/bInterfaceNumber")" = 02 ] || continue
        case $(cat "$usb/idVendor"):$(cat "$usb/idProduct") in
            1d57:fa55|1d57:fa60|3151:5007) printf '%s\n' "$path" ;;
        esac
    done
}

restore_terminal() {
    if [ -n "$tty_mode" ]; then
        stty "$tty_mode" <&3 || true
        tty_mode=
    fi
}

cleanup() {
    restore_terminal
    if [ -n "$temporary" ]; then
        if [ -f "$temporary/permissions" ]; then
            while read -r node identity group mode; do
                [ "$(stat -c '%t:%T:%i' "$node" 2>/dev/null || true)" = "$identity" ] || continue
                sudo chgrp "$group" "$node" && sudo chmod "$mode" "$node" || true
            done < "$temporary/permissions"
        fi
        rm -f -- "$temporary/x11-indicator" "$temporary/permissions" "$temporary/udev.rules" \
            "$temporary/udev.previous" "$temporary/details" "$temporary/test-output"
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
    for path in $(mouse_usb_paths); do
        node=/dev/${path##*/}
        if [ -r "$node" ] && [ -w "$node" ]; then continue; fi
        command -v sudo >/dev/null 2>&1 || { printf '%s\n' 'Для временного доступа к USB нужен sudo.' >&2; return 1; }
        stat -c '%n %t:%T:%i %g %a' "$node" >> "$temporary/permissions" || return
        printf '%s\n' 'Временный доступ к USB на время теста.'
        sudo chgrp "$(id -g)" "$node" && sudo chmod g+rw "$node" || return
    done
}

refresh_devices() {
    sudo udevadm control --reload-rules || return
    for path in $(mouse_usb_paths); do
        sudo udevadm trigger --action=add "$path" || return
    done
    sudo udevadm settle
}

install_usb_rule() {
    cat > "$temporary/udev.rules" <<'RULE' || return
SUBSYSTEM=="hidraw", ATTRS{idVendor}=="1d57", ATTRS{idProduct}=="fa55", ENV{X11_LIGHT_BATTERY}="1"
SUBSYSTEM=="hidraw", ATTRS{idVendor}=="1d57", ATTRS{idProduct}=="fa60", ENV{X11_LIGHT_BATTERY}="1"
SUBSYSTEM=="hidraw", ATTRS{idVendor}=="3151", ATTRS{idProduct}=="5007", ENV{X11_LIGHT_BATTERY}="1"
SUBSYSTEM=="hidraw", ENV{X11_LIGHT_BATTERY}=="1", ATTRS{bInterfaceNumber}=="02", TAG+="uaccess"
RULE
    if cmp -s "$temporary/udev.rules" "$rule"; then return 0; fi
    command -v udevadm >/dev/null 2>&1 && command -v sudo >/dev/null 2>&1 || {
        printf '%s\n' 'Для настройки USB нужны udevadm и sudo.' >&2; return 1;
    }
    if [ -f "$rule" ]; then cp -- "$rule" "$temporary/udev.previous" || return; fi
    printf '%s\n' 'Настройка доступа к мыши по USB.'
    sudo install -m 644 "$temporary/udev.rules" "$rule" || return
    if ! refresh_devices; then
        if [ -f "$temporary/udev.previous" ]; then
            sudo install -m 644 "$temporary/udev.previous" "$rule" || return
        else
            sudo rm -f -- "$rule" || return
        fi
        refresh_devices || true
        return 1
    fi
}

running() {
    for pid in $(pgrep -u "$(id -u)" -x x11-indicator 2>/dev/null || true); do
        [ "$(readlink "/proc/$pid/exe" 2>/dev/null || true)" != "$binary" ] || return 0
    done
    return 1
}

test_mouse() {
    download || return
    if [ -x "$binary" ] && running; then
        "$binary" --quit || return
        restart=1
    fi
    grant_test_access || return
    printf '%s\n' 'Снимите мышь с зарядки и пошевелите ею. Если у вас X11, смотрите на подсветку.'
    "$temporary/x11-indicator" --test > "$temporary/test-output"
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
}

remove_app() {
    "$binary" --quit || return
    if [ -f "$rule" ]; then
        sudo rm -- "$rule" || return
        refresh_devices || printf '%s\n' 'Переподключите USB, чтобы обновить разрешения.' >&2
    fi
    rm -f -- "$binary" "$autostart" || return
    rmdir -- "$bindir" 2>/dev/null || true
}

clear_terminal() {
    printf '\033[2J\033[H' >&3
}

draw_menu() {
    menu_row=0
    for menu_label in 'Проверка мыши' "$1" 'Выход'; do
        if [ "$menu_row" -eq "$menu_index" ]; then menu_marker='>'; else menu_marker=' '; fi
        printf '\r\033[2K%s %s\n' "$menu_marker" "$menu_label" >&3
        menu_row=$((menu_row + 1))
    done
}

read_menu_key() {
    # Keep a trailing character so command substitution preserves an Enter newline.
    menu_key=$(dd bs=1 count=1 <&3 2>/dev/null && printf '.') || return
    menu_key=${menu_key%.}
}

select_menu() {
    menu_index=0
    menu_escape=$(printf '\033')
    menu_newline=$(printf '\n.')
    menu_newline=${menu_newline%.}
    menu_return=$(printf '\r')
    menu_interrupt=$(printf '\003')
    tty_mode=$(stty -g <&3) || return
    stty -icanon -echo -isig min 1 time 0 <&3 || { restore_terminal; return 1; }
    clear_terminal
    printf 'Mouse Battery · ↑/↓ и Enter\n' >&3
    if [ -n "$status" ]; then printf '%s\n' "$status" >&3; fi
    if [ -n "$details" ]; then printf '%s\n' "$details" >&3; fi
    if [ -n "$status$details" ]; then printf '\n' >&3; fi
    draw_menu "$1"

    while read_menu_key; do
        case $menu_key in
            "$menu_interrupt") exit 130 ;;
            "$menu_newline"|"$menu_return")
                case $menu_index in 0) choice=test ;; 1) choice=manage ;; 2) choice=exit ;; esac
                restore_terminal
                return 0
                ;;
            "$menu_escape")
                # Arrow keys normally send ESC [ A/B or ESC O A/B. A bare Escape exits.
                stty min 0 time 1 <&3
                read_menu_key || break
                case $menu_key in
                    '['|O) read_menu_key || break ;;
                    '') choice=exit; restore_terminal; return 0 ;;
                    *) menu_key= ;;
                esac
                stty min 1 time 0 <&3
                case $menu_key in
                    A) menu_index=$(( (menu_index + 2) % 3 )) ;;
                    B) menu_index=$(( (menu_index + 1) % 3 )) ;;
                    *) continue ;;
                esac
                printf '\033[3A' >&3
                draw_menu "$1"
                ;;
            '') break ;;
        esac
    done
    restore_terminal
    return 1
}

main() {
    if [ "$(uname -s)" != Linux ] || [ "$(uname -m)" != x86_64 ]; then
        printf '%s\n' 'Для этого релиза требуется Linux x86_64.' >&2
        exit 1
    fi
    if ! ( : </dev/tty ) 2>/dev/null; then
        printf '%s\n' 'Откройте установщик в интерактивном терминале.' >&2
        exit 1
    fi
    exec 3<>/dev/tty
    status=
    details=
    while true; do
        if [ -x "$binary" ]; then action=Удалить; else action=Установить; fi
        select_menu "$action" || exit
        clear_terminal
        [ "$choice" != exit ] || exit 0
        temporary=$(mktemp -d "${TMPDIR:-/tmp}/mouse-battery.XXXXXXXX")
        case $choice:$action in
            test:*)
                page='Проверка мыши'
                run_action=test_mouse
                if [ -x "$binary" ]; then
                    success='Проверка мыши завершена.'
                else
                    success='Если проверка прошла, выберите «Установить».'
                fi
                failure='Тест не завершён.'
                ;;
            manage:Установить)
                page=$action
                run_action=install_app
                success='Mouse Battery установлена и добавлена в автозапуск.'
                failure='Установка не завершена.'
                ;;
            manage:Удалить)
                page=$action
                run_action=remove_app
                success='Mouse Battery удалена.'
                failure='Удаление не завершено.'
                ;;
        esac
        printf 'Mouse Battery · %s\n\n' "$page" >&3
        if "$run_action" 2>"$temporary/details"; then status=$success; else status=$failure; fi
        if [ -f "$temporary/test-output" ]; then
            details=$(cat "$temporary/test-output" "$temporary/details")
        else
            details=$(cat "$temporary/details")
        fi
        cleanup
    done
}

trap cleanup 0
trap 'exit 130' INT
trap 'exit 143' HUP TERM
main
