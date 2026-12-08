#!/bin/bash
# aurora-admin-v2
set -Eeuo pipefail
umask 022

export PATH=/usr/bin:/bin
export LC_ALL=C

unset BASH_ENV ENV CDPATH

[[ $EUID -eq 0 ]] || {
    echo "Administrator privileges required"
    exit 1
}

# Harmless authorization probe. Does not acquire the transaction lock.
if [[ "${1:-}" == "probe" ]]; then
    [[ $# -eq 1 ]] || exit 2
    exit 0
fi

exec 9>/run/lock/aurora-update.lock

/usr/bin/flock -n 9 || {
    echo "Another Aurora transaction is active"
    exit 1
}

action="${1:-}"
[[ $# -ge 1 ]] || exit 2
shift


# aurora-transfer-v3

download_config="/etc/aurora-updater-downloads.conf"

valid_download_settings() {
    local parallel="$1"
    local rate="$2"

    [[ "$parallel" =~ ^(0|[1-9][0-9]{0,1})$ ]] || return 1
    [[ "$rate" =~ ^(0|[1-9][0-9]{0,6})$ ]] || return 1

    (( parallel <= 32 )) || return 1
    (( rate <= 1048576 )) || return 1
}

run_pacman() (
    set -Eeuo pipefail

    # Do not resolve relative paths from a user's working directory.
    cd /

    parallel=0
    rate=0

    if [[ -f "$download_config" ]]; then
        read -r parallel rate extra < "$download_config"

        [[ -z "${extra:-}" ]] || {
            echo "Invalid download configuration"
            exit 1
        }

        valid_download_settings "$parallel" "$rate" || {
            echo "Invalid download configuration"
            exit 1
        }
    fi

    config="/etc/pacman.conf"

    if (( parallel > 0 || rate > 0 )); then
        tmp="$(mktemp /etc/.aurora-pacman.XXXXXX)"

        trap 'rm -f -- "$tmp"' EXIT

        xfer=""

        if (( rate > 0 )); then
            existing_xfer="$(/usr/bin/pacman-conf XferCommand)"

            if [[ -n "$existing_xfer" ]]; then
                echo "A custom XferCommand is already configured."
                echo "Aurora will not override it."
                exit 1
            fi

            [[ -x /usr/bin/curl ]] || {
                echo "curl is required for bandwidth-limited mode"
                exit 1
            }

            parallel=1

            xfer="/usr/bin/curl -q -L -f -C - --limit-rate ${rate}k -o %o %u"

            echo "AURORA_DOWNLOAD_MODE limited $rate KiB/s"
        else
            echo "AURORA_DOWNLOAD_MODE native $parallel"
        fi

        # Create an isolated configuration for this operation.
        # The real /etc/pacman.conf is never rewritten.

        /usr/bin/awk \
            -v streams="$parallel" \
            -v transfer="$xfer" '
            function emit_options() {
                if (streams > 0) {
                    print "ParallelDownloads = " streams
                }

                if (transfer != "") {
                    print "XferCommand = " transfer
                }
            }

            /^[[:space:]]*\[[^]]+\]/ {
                if (in_options) {
                    emit_options()
                }

                in_options = (
                    $0 ~ /^[[:space:]]*\[options\]/
                )

                if (in_options) {
                    found++
                }
            }

            in_options && \
            streams > 0 && \
            /^[[:space:]]*ParallelDownloads[[:space:]]*=/ {
                next
            }

            {
                print
            }

            END {
                if (in_options) {
                    emit_options()
                }

                if (found != 1) {
                    exit 1
                }
            }
        ' /etc/pacman.conf > "$tmp"

        chmod 0644 "$tmp"

        # Verify the generated configuration before running Pacman.
        actual="$(/usr/bin/pacman-conf \
            --config "$tmp" \
            ParallelDownloads)"

        [[ "$actual" == "$parallel" ]] || {
            echo "Failed to verify ParallelDownloads"
            exit 1
        }

        if (( rate > 0 )); then
            actual_xfer="$(/usr/bin/pacman-conf \
                --config "$tmp" \
                XferCommand)"

            [[ "$actual_xfer" == "$xfer" ]] || {
                echo "Failed to verify the transfer command"
                exit 1
            }
        fi

        config="$tmp"
    else
        echo "AURORA_DOWNLOAD_MODE native system-default"
    fi

    argv=(
        /usr/bin/pacman
        --config "$config"
        --color never
        -Syu
        --needed
        --noconfirm
        --
        "$@"
    )

    # All arguments originate from the validated package names
    # and root-created configuration above. Quote each argument.

    printf -v command '%q ' "${argv[@]}"

    export SHELL=/bin/bash
    export TERM=xterm
    export LC_ALL=C

    echo "AURORA_PACMAN_BEGIN $(date +%s)"

    # A pseudo-terminal enables Pacman's actual progress output.
    # This keeps the original signature and transaction mechanisms.
    # No timeout is imposed on the package transaction.

    if /usr/bin/script \
        --quiet \
        --flush \
        --return \
        --command "stty cols 180 rows 40; exec $command" \
        /dev/null </dev/null
    then
        echo
        echo "AURORA_PACMAN_END 0"
    else
        rc=$?

        echo
        echo "AURORA_PACMAN_END $rc"

        exit "$rc"
    fi
)


case "$action" in

    # aurora-repository-v4
    add-repository)
        [[ $# -eq 2 ]] || exit 2

        # This operation requires authenticated Polkit.
        # It is deliberately excluded from NOPASSWD rules.
        [[ "${PKEXEC_UID:-}" =~ ^[0-9]+$ ]] || exit 1
        [[ "$PKEXEC_UID" != 0 ]] || exit 1

        repo="$1"
        url="$2"

        [[ "$repo" =~ ^[A-Za-z0-9][A-Za-z0-9._-]{0,62}$ ]] || exit 2
        [[ "${repo,,}" != options ]] || exit 2
        [[ ${#url} -le 1000 ]] || exit 2

        # Only the standard Pacman variables are permitted.
        url_check="${url//\$repo/repo}"
        url_check="${url_check//\$arch/arch}"

        url_pattern='^https://[A-Za-z0-9.-]+(:[0-9]{1,5})?(/[A-Za-z0-9._~/%+-]*)?$'

        [[ "$url_check" =~ $url_pattern ]] || {
            echo "Invalid repository URL"
            exit 2
        }

        [[ ! -e /var/lib/pacman/db.lck ]] || {
            echo "Pacman transaction is active"
            exit 1
        }

        config="/etc/pacman.conf"

        [[ -f "$config" && ! -L "$config" ]] || {
            echo "Unsupported pacman.conf configuration"
            exit 1
        }

        existing="$(/usr/bin/pacman-conf --repo-list)"

        if grep -Fxiq -- "$repo" <<< "$existing"; then
            echo "Repository already exists: $repo"
            exit 1
        fi

        tmp="$(mktemp /etc/.aurora-repo.XXXXXX)"

        trap 'rm -f -- "$tmp"' EXIT

        cat -- "$config" > "$tmp"

        printf '\n[%s]\n' "$repo" >> "$tmp"

        printf '%s\n' \
            'SigLevel = Required DatabaseOptional' \
            >> "$tmp"

        printf 'Server = %s\n' "$url" >> "$tmp"

        chown --reference="$config" "$tmp"
        chmod --reference="$config" "$tmp"

        # Verify the complete configuration before replacing it.
        parsed="$(/usr/bin/pacman-conf \
            --config "$tmp" \
            --repo-list)"

        grep -Fxq -- "$repo" <<< "$parsed" || {
            echo "Repository configuration verification failed"
            exit 1
        }

        backup="$(mktemp /etc/pacman.conf.aurora.XXXXXX)"

        cp -p -- "$config" "$backup"

        mv -T -- "$tmp" "$config"

        echo "Repository installed: $repo"
        echo "Backup: $backup"
        echo "No package installation has been performed."
        ;;


    download-settings)
        [[ $# -eq 2 ]] || exit 2

        valid_download_settings "$1" "$2" || {
            echo "Invalid download preferences"
            exit 2
        }

        if (( $2 > 0 )); then
            [[ -x /usr/bin/curl ]] || {
                echo "curl is not installed"
                exit 1
            }

            existing_xfer="$(/usr/bin/pacman-conf XferCommand)"

            [[ -z "$existing_xfer" ]] || {
                echo "Existing XferCommand must be preserved"
                exit 1
            }
        fi

        tmp="$(mktemp /etc/.aurora-downloads.XXXXXX)"

        trap 'rm -f -- "$tmp"' EXIT

        printf '%s %s\n' "$1" "$2" > "$tmp"

        chown root:root "$tmp"
        chmod 0644 "$tmp"

        mv -T -- "$tmp" "$download_config"

        echo "Download preferences saved"
        ;;



    authorize|revoke)
        [[ $# -eq 0 ]] || exit 2

        # Authorization changes must originate from authenticated Polkit.
        uid="${PKEXEC_UID:-}"

        [[ "$uid" =~ ^[0-9]+$ ]] || {
            echo "Polkit authorization required"
            exit 1
        }

        [[ "$uid" != "0" ]] || exit 1

        entry="$(/usr/bin/getent passwd "$uid")"

        IFS=: read -r account password actual_uid remainder <<< "$entry"

        [[ "$actual_uid" == "$uid" ]] || exit 1

        [[ "$account" =~ ^[a-z_][a-z0-9_-]*$ ]] || {
            echo "Unsupported account name"
            exit 1
        }

        policy="/etc/sudoers.d/aurora-updater"

        # Do not replace policies belonging to another account.
        if [[ -e "$policy" || -L "$policy" ]]; then
            [[ -f "$policy" && ! -L "$policy" ]] || exit 1

            while IFS= read -r line || [[ -n "$line" ]]; do
                [[ "$line" == "$account ALL=(root) "* ]] || {
                    echo "Existing Aurora policy belongs to another account"
                    exit 1
                }
            done < "$policy"
        fi

        /usr/bin/visudo -c >/dev/null

        work="$(mktemp -d /etc/sudoers.d/.aurora-policy.XXXXXX)"

        trap 'rm -rf -- "$work"' EXIT

        had_previous=0

        if [[ -f "$policy" ]]; then
            cp -a -- "$policy" "$work/previous"
            had_previous=1
        fi

        rollback() {
            if (( had_previous )); then
                mv -T -- "$work/previous" "$policy"
            else
                rm -f -- "$policy"
            fi
        }

        if [[ "$action" == "authorize" ]]; then
            cat > "$work/new" <<RULES
$account ALL=(root) NOPASSWD: NOSETENV: /usr/local/libexec/aurora-update probe
$account ALL=(root) NOPASSWD: NOSETENV: /usr/local/libexec/aurora-update update
$account ALL=(root) NOPASSWD: NOSETENV: /usr/local/libexec/aurora-update mirrors *
$account ALL=(root) NOPASSWD: NOSETENV: /usr/local/libexec/aurora-update cachy
$account ALL=(root) NOPASSWD: NOSETENV: /usr/local/libexec/aurora-update flatpak
$account ALL=(root) NOPASSWD: NOSETENV: /usr/local/libexec/aurora-update snap
RULES

            chown root:root "$work/new"
            chmod 0440 "$work/new"

            /usr/bin/visudo -cf "$work/new"

            mv -T -- "$work/new" "$policy"
        else
            rm -f -- "$policy"
        fi

        if ! /usr/bin/visudo -c; then
            rollback
            echo "Invalid sudo configuration; previous policy restored"
            exit 1
        fi

        echo "Aurora administrator policy: $action successful"
        ;;

    update)
        [[ $# -le 200 ]] || exit 2

        for package in "$@"; do
            [[ "$package" =~ ^[a-zA-Z0-9@._+][a-zA-Z0-9@._+-]*$ ]] || {
                echo "Invalid package name"
                exit 2
            }

            [[ ${#package} -le 150 ]] || exit 2
        done

        if [[ -e /var/lib/pacman/db.lck ]]; then
            echo "Pacman database is locked"
            exit 1
        fi

        run_pacman "$@"
        ;;

    mirrors)
        [[ $# -eq 5 ]] || exit 2

        countries="$1"
        sort="$2"
        latest="$3"
        count="$4"
        age="$5"

        [[ "$countries" =~ ^[a-zA-Z,\ .-]*$ ]] || exit 2
        [[ "$countries" != -* ]] || exit 2
        [[ ${#countries} -le 500 ]] || exit 2

        case "$sort" in
            rate|age|score|delay) ;;
            *) exit 2 ;;
        esac

        for number in "$latest" "$count" "$age"; do
            [[ "$number" =~ ^[1-9][0-9]{0,2}$ ]] || exit 2
        done

        (( latest <= 100 )) || exit 2
        (( count <= latest )) || exit 2
        (( age <= 168 )) || exit 2

        tmp="$(mktemp /etc/pacman.d/.aurora-mirrors.XXXXXX)"
        trap 'rm -f -- "$tmp"' EXIT

        args=(
            --protocol https
            --age "$age"
            --latest "$latest"
            --number "$count"
            --sort "$sort"
            --connection-timeout 8
            --download-timeout 15
            --save "$tmp"
        )

        if [[ -n "$countries" ]]; then
            args+=(--country "$countries")
        fi

        /usr/bin/timeout --kill-after=10s 600s \
            /usr/bin/reflector "${args[@]}"

        grep -Eq '^Server[[:space:]]*=[[:space:]]*https://' "$tmp" || {
            echo "No valid HTTPS mirrors. Existing mirrorlist preserved."
            exit 1
        }

        if [[ -e /etc/pacman.d/mirrorlist ]]; then
            cp -a /etc/pacman.d/mirrorlist \
                /etc/pacman.d/mirrorlist.aurora.bak
        fi

        chmod 644 "$tmp"

        mv -T -- "$tmp" /etc/pacman.d/mirrorlist

        echo "Arch mirrorlist updated successfully"
        ;;

    cachy)
        [[ $# -eq 0 ]] || exit 2
        [[ -x /usr/bin/cachyos-rate-mirrors ]] || exit 1

        /usr/bin/cachyos-rate-mirrors
        ;;

    flatpak)
        [[ $# -eq 0 ]] || exit 2

        /usr/bin/flatpak \
            --system update \
            --noninteractive \
            --assumeyes
        ;;

    snap)
        [[ $# -eq 0 ]] || exit 2

        /usr/bin/snap refresh
        ;;

    *)
        echo "Unknown operation"
        exit 2
        ;;
esac
