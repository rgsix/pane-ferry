"""Probe extension negotiation, touch isolation and real NV12 encoding.

PANEFERRY_TEST_VIRTUAL_DISPLAY=1 also creates and removes distinct WindowServer
extension and isolation outputs. PANEFERRY_TEST_EXTENSION_CAPTURE=1 exercises ScreenCaptureKit only
when recording permission already exists. Pointer events stay in the fixture.
"""
from mac_publisher_boundaries import run_publisher_probe

if __name__ == '__main__':
    run_publisher_probe('MacScreenExtensionSmoke.swift')
