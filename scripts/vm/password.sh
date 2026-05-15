#!/usr/bin/env bash
# What ssh asks for the password of a user of the virtual machine (machine.sh), with whose it is in the question:
# "ana@127.0.0.1's password: ". They are made up, of that machine alone, and given to its users by make.sh
echo "${1%%@*}-test-pw"
