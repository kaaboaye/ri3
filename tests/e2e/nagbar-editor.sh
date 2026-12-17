#!/bin/sh
# $EDITOR and $PAGER of nagbar.sh. As an editor it repairs the config it is given, as a pager it keeps what it shows.
case $1 in
    *.config)
        echo "$(basename "$1")" >/src/target/e2e/nagbar-editor.txt
        sed -i 's/^frobnicate.*/show_marks yes/' "$1"
        ;;
    *) cp "$1" /src/target/e2e/nagbar-pager.txt ;;
esac
