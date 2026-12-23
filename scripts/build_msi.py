"""Build a per-user MSI from the already validated ZIP. Requires wixl 0.106."""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import uuid
import xml.etree.ElementTree as ET
import zipfile

# Upper case: Windows Installer accepts no other GUID spelling (ICE24).
UPGRADE_CODE = '05D21634-622C-4CF2-9346-AF977CE75B87'
NAMESPACE = uuid.UUID(UPGRADE_CODE)
APP_ID = 'SuiSuiView.Installed'
INSTALLER_KEY = r'Software\BK927\SuiSuiView\Installer'
CAPABILITIES = rf'Software\BK927\SuiSuiView\Associations\{APP_ID}\Capabilities'
REGISTERED_APPS = r'Software\RegisteredApplications'
# What setup has registered by default so far: one value per file type, plus
# OFFERED_APP for the Default apps entry. See remembered_choices().
OFFERED_KEY = INSTALLER_KEY + r'\Offered'
OFFERED_APP = 'Application'
HOME_URL = 'https://github.com/BK927/SuiSuiView'
SET_INSTALL_LOCATION_ACTION = 'SetArpInstallLocation'
# The finish dialog's "Open Windows Default Apps" box. Type 51 puts explorer's
# path in a property, then type 50 runs it with SuiSuiView's own page in
# Settings > Apps > Default apps (registered under RegisteredApplications).
OPEN_DEFAULT_APPS_PROPERTY = 'SUI_OPEN_DEFAULT_APPS'
EXPLORER_PROPERTY = 'SUI_EXPLORER'
SET_EXPLORER_ACTION = 'SetExplorerPath'
OPEN_DEFAULT_APPS_ACTION = 'OpenDefaultApps'
DEFAULT_APPS_URI = f'ms-settings:defaultapps?registeredAppUser={APP_ID}'
# The finish dialog's "Launch SuiSuiView" box, checked by default. Type 226
# (EXE, Directory source, async, no wait) quotes the path itself, so a user
# name with spaces still starts the right program.
LAUNCH_APP_PROPERTY = 'SUI_LAUNCH_APP'
LAUNCH_APP_ACTION = 'LaunchSuiSuiView'
APP_ICON = Path(__file__).resolve().parent.parent / 'assets' / 'app-icon.ico'
# Drawn by scripts/make_installer_art.py from the app icon.
INSTALLER_ART = Path(__file__).resolve().parent.parent / 'assets' / 'installer'
BAND_BINARY, WHITE_BINARY = 'SuiSuiViewBand', 'SuiSuiViewWhite'
ARP_ICON = 'SuiSuiView.ico'
# The dialogs speak Korean or English. Korean text needs code page 949 in the
# database. It is shown only when the system code page is 949 as well, so no
# Korean string is ever converted through another code page; everyone else
# sees English, which every code page can show. wixl 0.106 cannot set the
# string pool's code page (Product/@Codepage only reaches the summary stream)
# and crashes converting Korean, so build() applies both afterwards.
DATABASE_CODEPAGE = 949
# CustomAction.Target is a 255-character column.
KOREAN_TARGET_LIMIT = 255
KOREAN_UI = 'UserLanguageID = 1042 AND SystemLanguageID = 1042'
# Windows Installer looks fonts up by the name the system locale shows: on
# Korean Windows "Malgun Gothic" falls back to Gulim, "맑은 고딕" does not. The
# XML carries the English name (wixl cannot store Hangul); build() swaps it.
KOREAN_FONT_PLACEHOLDER, KOREAN_FONT = 'Malgun Gothic', '맑은 고딕'
# Set by the maintenance dialog's Remove button, or by a command-line removal
# with UI (`msiexec /x`, or REMOVE=ALL or REMOVE=Application with /i).
REMOVING_PROPERTY = 'SuiRemoving'
PRIMARY_BUTTON_PROPERTY = 'SuiPrimaryButton'
INSTALL_MODE = 'NOT Installed AND NOT WIX_UPGRADE_DETECTED'
UPGRADE_MODE = 'NOT Installed AND WIX_UPGRADE_DETECTED'
REPAIR_MODE = f'Installed AND NOT {REMOVING_PROPERTY}'
REMOVE_MODE = f'Installed AND {REMOVING_PROPERTY}'
# The package has one feature, so removing it by name from the command line
# (`msiexec /i ... REMOVE=Application`) uninstalls the product like REMOVE=ALL.
FEATURE_ID = 'Application'
FULL_REMOVE = f'(REMOVE~="ALL" OR REMOVE~="{FEATURE_ID}")'
# Key: (English, Korean). Each key becomes the property SuiStr_<key>, English
# in the Property table and Korean set by one type 51 action in the UI
# sequence. Use the app's own words (설정, 읽기 기록, 연결 프로그램, 기본 앱).
# Korean quotes are ‘ ’: msibuild's SQL strings cannot contain an apostrophe.
UI_STRINGS = {
    'SetupTitle': ('SuiSuiView Setup', 'SuiSuiView 설치'),
    'Version': ('Version', '버전'),
    'InstallLocation': ('Install location:', '설치 위치:'),
    'Cancel': ('Cancel', '취소'),
    'Close': ('&Close', '닫기(&C)'),
    'Finish': ('&Finish', '마침(&F)'),
    'Install': ('&Install', '설치(&I)'),
    'Update': ('&Update', '업데이트(&U)'),
    'Repair': ('&Repair', '복구(&R)'),
    'Remove': ('Re&move', '제거(&M)'),
    'Retry': ('&Retry', '다시 시도(&R)'),
    'Ignore': ('C&ontinue', '계속(&O)'),
    'Yes': ('&Yes', '예(&Y)'),
    'No': ('&No', '아니요(&N)'),
    'WelcomeTitleInstall': ('Install SuiSuiView', 'SuiSuiView를 설치합니다'),
    'WelcomeTitleUpgrade': ('Update SuiSuiView', 'SuiSuiView를 업데이트합니다'),
    'WelcomeBodyInstall': (
        'SuiSuiView installs for your Windows account only, so administrator access is not '
        'needed.\n'
        '\n'
        'It is added to Open with for image and comic files; your default apps stay as they '
        'are. There are no automatic updates.',
        '이 Windows 계정에만 설치하므로 관리자 권한이 필요하지 않습니다.\n'
        '\n'
        '이미지와 만화 파일의 ‘연결 프로그램’ 목록에 SuiSuiView를 추가하지만,\n'
        '지금 쓰는 기본 앱은 바꾸지 않습니다. 자동 업데이트 기능은 없습니다.'),
    'WelcomeBodyUpgrade': (
        'Setup replaces the installed SuiSuiView with this version. Your settings and '
        'reading history are kept.\n'
        '\n'
        'If SuiSuiView is open, close it first.',
        '설치되어 있는 SuiSuiView를 이 버전으로 바꿉니다.\n'
        '설정과 읽기 기록은 그대로 유지됩니다.\n'
        '\n'
        'SuiSuiView가 열려 있다면 먼저 닫아 주세요.'),
    'MaintenanceTitle': ('Already installed', '이미 설치되어 있습니다'),
    'MaintenanceBody': (
        'Repair reinstalls missing files and Windows registrations.\n'
        '\n'
        'Remove uninstalls SuiSuiView.\n'
        '\n'
        'Either way, your settings and reading history are kept.',
        '복구를 누르면 빠진 파일과 Windows 등록 정보를 다시 설치합니다.\n'
        '제거를 누르면 SuiSuiView를 지웁니다.\n'
        '\n'
        '어느 쪽을 골라도 설정과 읽기 기록은 그대로 남습니다.'),
    'ProgressTitleInstall': ('Installing SuiSuiView', '설치하는 중입니다'),
    'ProgressTitleUpgrade': ('Updating SuiSuiView', '업데이트하는 중입니다'),
    'ProgressTitleRepair': ('Repairing SuiSuiView', '복구하는 중입니다'),
    'ProgressTitleRemove': ('Removing SuiSuiView', '제거하는 중입니다'),
    'ProgressBody': ('Please wait.', '잠시 기다려 주세요.'),
    'ExitTitleInstall': ('SuiSuiView is installed', '설치를 마쳤습니다'),
    'ExitTitleUpgrade': ('SuiSuiView is updated', '업데이트를 마쳤습니다'),
    'ExitTitleRepair': ('SuiSuiView is repaired', '복구를 마쳤습니다'),
    'ExitTitleRemove': ('SuiSuiView is removed', '제거를 마쳤습니다'),
    'ExitBody': (
        'Open SuiSuiView from the Start menu, or choose it in Open with for an image or '
        'comic file.\n'
        '\n'
        'Only you can choose default apps. To open files with a double-click, select '
        'SuiSuiView in Windows Default Apps.',
        '시작 메뉴에서 SuiSuiView를 열거나, 이미지·만화 파일의\n'
        '‘연결 프로그램’에서 고를 수 있습니다.\n'
        '\n'
        'Windows에서는 기본 앱을 사용자만 정할 수 있습니다.\n'
        '파일을 두 번 눌러 바로 열려면 Windows 기본 앱 설정에서\n'
        'SuiSuiView를 선택하세요.'),
    'ExitBodyRemove': (
        'Your settings and reading history stay in the folder below, so you can continue '
        'where you left off if you install SuiSuiView again.',
        '설정과 읽기 기록은 아래 폴더에 남아 있으므로,\n'
        '다시 설치하면 이어서 쓸 수 있습니다.'),
    'LaunchApp': ('&Launch SuiSuiView', 'SuiSuiView 실행(&L)'),
    'OpenDefaultApps': ('&Open Windows Default Apps', 'Windows 기본 앱 설정 열기(&O)'),
    'CancelledTitleInstall': ('Setup was cancelled', '설치를 취소했습니다'),
    'CancelledTitleUpgrade': ('Update was cancelled', '업데이트를 취소했습니다'),
    'CancelledTitleRepair': ('Repair was cancelled', '복구를 취소했습니다'),
    'CancelledTitleRemove': ('Removal was cancelled', '제거를 취소했습니다'),
    'CancelledBodyInstall': (
        'SuiSuiView was not installed, and nothing on this PC was changed.',
        'SuiSuiView를 설치하지 않았고, 이 PC에서 바뀐 내용은 없습니다.'),
    'CancelledBodyUpgrade': (
        'If you cancelled while setup was copying files, the previous version may already be '
        'removed.\n'
        '\n'
        'Run this setup again to install SuiSuiView. Your settings and reading history are '
        'kept.',
        '파일을 복사하는 중에 취소했다면\n'
        '이전 버전이 이미 제거되었을 수 있습니다.\n'
        '\n'
        '이 설치 파일을 다시 실행하면 SuiSuiView를 설치할 수 있고,\n'
        '설정과 읽기 기록은 그대로 남아 있습니다.'),
    'CancelledBodyKept': ('SuiSuiView stays installed as it was.', 'SuiSuiView는 이전 상태 그대로 설치되어 있습니다.'),
    'ErrorTitle': ('Setup could not finish', '작업을 마치지 못했습니다'),
    'ErrorBody': (
        'Setup stopped because of a problem and undid its changes.',
        '문제가 생겨 작업을 멈추고, 바꾼 내용은 되돌렸습니다.'),
    'ErrorBodyUpgrade': (
        'Setup stopped because of a problem. The previous version may already be removed, '
        'but your settings and reading history are kept. Run this setup again to install '
        'SuiSuiView.',
        '문제가 생겨 작업을 멈췄습니다. 이전 버전이 이미 제거되었을 수 있지만,\n'
        '설정과 읽기 기록은 그대로 남아 있습니다.\n'
        '이 설치 파일을 다시 실행해 SuiSuiView를 설치하세요.'),
    'ErrorBodyDowngrade': (
        'A newer SuiSuiView is already installed, so this version was not installed. Nothing '
        'on this PC was changed.',
        '더 새로운 버전이 이미 설치되어 있어서 이 버전은 설치하지 않았습니다.\n'
        '이 PC에서 바뀐 내용은 없습니다.'),
    'ErrorLog': (
        'To find the cause, run setup again from a command prompt with this command:',
        '원인을 확인하려면 명령 프롬프트에서 다음 명령으로\n'
        '다시 실행해 기록을 남기세요.'),
    'FilesInUseTitle': ('Files are in use', '사용 중인 파일이 있습니다'),
    'FilesInUseBody': (
        'The programs below use files that setup must replace. Close them, then select '
        'Retry. If you select Continue, Windows may need to restart to finish.',
        '아래 프로그램이 설치에 필요한 파일을 쓰고 있습니다.\n'
        '프로그램을 닫은 뒤 ‘다시 시도’를 누르세요.\n'
        '‘계속’을 누르면 마무리하려고 Windows를\n'
        '다시 시작해야 할 수 있습니다.'),
    'CancelConfirm': ('Stop now? Changes made so far will be undone.', '지금 멈출까요?\n지금까지 바뀐 내용은 되돌립니다.'),
    'CancelConfirmUpgrade': (
        'Stop the update? The previous version may already be removed. If so, run this setup '
        'again to install SuiSuiView.',
        '업데이트를 멈출까요? 이전 버전이\n'
        '이미 제거되었을 수 있으며, 그렇다면\n'
        '이 설치 파일을 다시 실행해\n'
        'SuiSuiView를 설치해야 합니다.'),
    'Need64Bit': ('SuiSuiView needs 64-bit Windows.', 'SuiSuiView는 64비트 Windows에서만 실행됩니다.'),
    'PerUserOnly': (
        'This setup installs SuiSuiView for the current user only.',
        '이 설치 파일은 현재 사용자 계정에만 SuiSuiView를 설치합니다.'),
    'Downgrade': ('A newer SuiSuiView is already installed.', '더 새로운 버전의 SuiSuiView가 이미 설치되어 있습니다.'),
}
# InstallUISequence numbers taken by standard actions below LaunchConditions
# (100): FindRelatedProducts 25, PrepareDlg 49, AppSearch 50.
RESERVED_UI_SEQUENCES = frozenset({25, 49, 50})


def ui_string(key: str) -> str:
    """Formatted reference to a UI string property."""
    if key not in UI_STRINGS:
        raise KeyError(key)
    return f'[SuiStr_{key}]'


def korean_placeholder(key: str) -> str:
    return f'SuiSuiView Korean text placeholder {key}'


def korean_targets() -> dict[str, str]:
    """Korean UI text by custom action, checked for what msibuild can store."""
    targets = {}
    for key, (_, korean) in UI_STRINGS.items():
        if "'" in korean or len(korean.encode(f'cp{DATABASE_CODEPAGE}')) > KOREAN_TARGET_LIMIT:
            raise ValueError(f'Korean UI string {key} has an apostrophe or is too long')
        targets['SuiKo_' + key] = korean
    return targets


def identity(prefix: str, value: str) -> str:
    return prefix + hashlib.sha256(value.encode()).hexdigest()[:28]


def guid(value: str) -> str:
    return str(uuid.uuid5(NAMESPACE, value)).upper()


def node(parent, tag, **attrs):
    return ET.SubElement(parent, tag, {k: str(v) for k, v in attrs.items()})


def sql_string(value: str) -> str:
    # libmsi's SQL tokenizer ends a string at the next apostrophe and has no
    # escape for it.
    if "'" in value:
        raise ValueError(f'msibuild SQL cannot carry an apostrophe: {value!r}')
    return "'" + value + "'"


def sql(msi: Path, *queries: str) -> None:
    """Run the queries in one msibuild session, which rewrites the file once."""
    args = ['msibuild', str(msi)]
    for query in queries:
        args += ['-q', query]
    subprocess.run(args, check=True)


def insert_rows(msi: Path, rows: list[tuple[str, dict[str, str | int]]]) -> None:
    """Insert rows so that Windows Installer can still read the tables.

    Windows Installer reads a table only if its rows are sorted by the string
    pool ids of the key columns; otherwise opening it fails (error 2211, the
    install stops at "Preparing to install"). libmsi places a new row by
    comparing ids, but a string new to the pool has no id yet, so the row
    goes last and the string then takes a free slot with a lower id. Adding
    every string to a scratch table first gives each one its id before the
    real rows are placed; the scratch table is dropped afterwards.
    """
    strings = sorted({v for _, row in rows for v in row.values() if isinstance(v, str)})
    queries = ['CREATE TABLE `SuiStringPool` (`Value` CHAR(255) NOT NULL PRIMARY KEY `Value`)']
    queries += [f'INSERT INTO `SuiStringPool` (`Value`) VALUES ({sql_string(v)})' for v in strings]
    for table, row in rows:
        values = ', '.join(sql_string(v) if isinstance(v, str) else str(int(v)) for v in row.values())
        queries.append(f"INSERT INTO `{table}` ({', '.join(f'`{c}`' for c in row)}) VALUES ({values})")
    queries.append('DROP TABLE `SuiStringPool`')
    sql(msi, *queries)


NON_TABBABLE_CONTROL_TYPES = frozenset({'Text', 'Line', 'Bitmap', 'Icon', 'GroupBox', 'ProgressBar'})


DIALOG_WIDTH, DIALOG_HEIGHT = 370, 234
LINE_Y, BUTTON_Y = 196, 205
# Right to left: the default button, then the others.
BUTTON_X = (270, 185, 100)
# Page layout (owner's choice 2026-12-17, mockup B): a white page with a
# 52-unit header band (title, version, app icon at the right), the text
# below it, and the usual grey button bar. The page is drawn by bitmaps:
# assets/installer/band.bmp, then white.bmp tiles around any progress bar or
# list box, because a bitmap painted over those controls hides them.
BAND_HEIGHT = 52
CONTENT_X, CONTENT_WIDTH, TITLE_WIDTH = 20, 330, 290
BODY_Y = 66
MUTED = {'Red': '96', 'Green': '96', 'Blue': '96'}


def add_ui(product, fragment):
    # First-party UI: no WiX UI extension, DLL or third-party artwork is bundled.
    ui = node(fragment, 'UI', Id='SuiSuiViewUI')
    # Segoe UI has no Hangul, and on Korean Windows Windows Installer maps it
    # to Gulim; Korean pages use Malgun Gothic, the Korean UI font.
    for suffix, face in (('', 'Segoe UI'), ('Ko', KOREAN_FONT_PLACEHOLDER)):
        node(ui, 'TextStyle', Id='SuiNormal' + suffix, FaceName=face, Size='9')
        node(ui, 'TextStyle', Id='SuiTitle' + suffix, FaceName=face, Size='11', Bold='yes')
        node(ui, 'TextStyle', Id='SuiMuted' + suffix, FaceName=face, Size='9', **MUTED)
    node(ui, 'Property', Id='DefaultUIFont', Value='SuiNormal')
    node(product, 'CustomAction', Id='SuiKoFont', Property='DefaultUIFont', Value='SuiNormalKo')
    seq = node(ui, 'InstallUISequence')
    node(seq, 'Custom', Action='SuiKoFont', Sequence=99).text = KOREAN_UI
    # Korean strings are set before LaunchConditions (100), so even the
    # launch condition messages follow the language.
    free = iter(n for n in range(1, 99) if n not in RESERVED_UI_SEQUENCES)
    for key, (english, _) in UI_STRINGS.items():
        prop = ui_string(key)[1:-1]
        node(ui, 'Property', Id=prop, Value=english)
        action = 'SuiKo_' + key
        # build() replaces this placeholder with the Korean text. Each one is
        # a string no other row uses, so that UPDATE can match nothing else.
        node(product, 'CustomAction', Id=action, Property=prop, Value=korean_placeholder(key))
        node(seq, 'Custom', Action=action, Sequence=next(free)).text = KOREAN_UI
    # After FindRelatedProducts, which sets WIX_UPGRADE_DETECTED.
    for action, prop, value, sequence, condition in [
        ('SuiPrimaryInstall', PRIMARY_BUTTON_PROPERTY, ui_string('Install'), 1010, '1'),
        ('SuiPrimaryUpdate', PRIMARY_BUTTON_PROPERTY, ui_string('Update'), 1011, 'WIX_UPGRADE_DETECTED'),
        ('SuiRemovingFromCommandLine', REMOVING_PROPERTY, '1', 1012, FULL_REMOVE),
    ]:
        node(product, 'CustomAction', Id=action, Property=prop, Value=value)
        node(seq, 'Custom', Action=action, Sequence=sequence).text = condition
    # Unchecked unless the user ticks it: no Property row for the Default
    # Apps box. Launch is checked by default (owner decision 2026-12-17).
    node(ui, 'Property', Id=LAUNCH_APP_PROPERTY, Value='1')

    def dialog(name, width=DIALOG_WIDTH, height=DIALOG_HEIGHT, **attrs):
        return node(ui, 'Dialog', Id=name, Width=width, Height=height, Title=ui_string('SetupTitle'), **attrs)

    # wixl 0.106 sets Dialog.Control_First to the first child <Control>, while
    # chaining Control.Control_Next only across interactive controls. Adding
    # buttons and check boxes before any static control keeps Control_First
    # inside the Control_Next loop and avoids MSI error 2834.
    def button(d, control_id, text, x, events, y=BUTTON_Y, width=80, default=False, cancel=False):
        attrs = {}
        if default:
            attrs['Default'] = 'yes'
        if cancel:
            attrs['Cancel'] = 'yes'
        c = node(d, 'Control', Id=control_id, Type='PushButton', X=x, Y=y, Width=width, Height=20,
                 Text=text, **attrs)
        # Events run in Order. wixl reads the Condition attribute; the text
        # keeps the WiX v3 form. A '[Name]' event sets that property.
        for order, (event, value, condition) in enumerate(events, 1):
            target = {'Property': event[1:-1]} if event.startswith('[') else {'Event': event}
            node(c, 'Publish', **target, Value=value, Order=order, Condition=condition).text = condition
        return c

    def checkbox(d, control_id, prop, text, y):
        # In the grey button bar: a check box paints its own grey background,
        # which would show as a box on the white page.
        node(d, 'Control', Id=control_id, Type='CheckBox', X=CONTENT_X, Y=y, Width=240, Height=14,
             Property=prop, CheckBoxValue='1', Text=text, HideCondition=REMOVING_PROPERTY)

    def text(d, control_id, value, x, y, width, height, show=None, hide=None):
        # Transparent: the white page bitmap shows through.
        attrs = {'NoPrefix': 'yes', 'Transparent': 'yes'}
        # ControlCondition has no order column, and Windows Installer does not
        # say which of a Show and a Hide row wins when both hold: a control
        # gets one or the other.
        if show and hide:
            raise ValueError(f'{control_id}: fold the hide condition into the show condition')
        if show:
            attrs.update(Hidden='yes', ShowCondition=show)
        if hide:
            attrs['HideCondition'] = hide
        node(d, 'Control', Id=control_id, Type='Text', X=x, Y=y, Width=width, Height=height,
             Text=value, **attrs)

    def styled(d, control_id, value, style, x, y, width, height, condition=None):
        """The control twice, in the Segoe UI and the Malgun Gothic style.

        A text style cannot follow the language the way DefaultUIFont does.
        """
        for language, suffix, holds in (('', '', f'NOT ({KOREAN_UI})'), ('Ko', 'Ko', f'({KOREAN_UI})')):
            show = holds if condition is None else f'({condition}) AND {holds}'
            text(d, control_id + language, f'{{\\{style}{suffix}}}' + value, x, y, width, height, show=show)

    def variants(d, control_id, keys, x, y, width, height):
        """One control per (condition, string key); exactly one condition holds."""
        for suffix, condition, key in keys:
            text(d, control_id + suffix, ui_string(key), x, y, width, height, show=condition)

    def page(d, titles, hole=None):
        # TabSkip: wixl 0.106 otherwise chains Bitmap controls into the tab order.
        tiles = [('Band', BAND_BINARY, 0, 0, DIALOG_WIDTH, BAND_HEIGHT)]
        if hole is None:
            tiles.append(('Page', WHITE_BINARY, 0, BAND_HEIGHT, DIALOG_WIDTH, LINE_Y - BAND_HEIGHT))
        else:
            x, y, w, h = hole
            tiles += [('PageTop', WHITE_BINARY, 0, BAND_HEIGHT, DIALOG_WIDTH, y - BAND_HEIGHT),
                      ('PageLeft', WHITE_BINARY, 0, y, x, h),
                      ('PageRight', WHITE_BINARY, x + w, y, DIALOG_WIDTH - x - w, h),
                      ('PageBottom', WHITE_BINARY, 0, y + h, DIALOG_WIDTH, LINE_Y - y - h)]
        for control_id, binary, x, y, w, h in tiles:
            node(d, 'Control', Id=control_id, Type='Bitmap', X=x, Y=y, Width=w, Height=h, Text=binary,
                 TabSkip='yes')
        for suffix, condition, key in titles:
            styled(d, 'Title' + suffix, ui_string(key), 'SuiTitle', CONTENT_X, 13, TITLE_WIDTH, 20, condition)
        styled(d, 'Version', f'{ui_string("Version")} [ProductVersion]', 'SuiMuted', CONTENT_X, 34,
               TITLE_WIDTH, 13)
        node(d, 'Control', Id='BottomLine', Type='Line', X=0, Y=LINE_Y, Width=DIALOG_WIDTH, Height=0)

    def body(d, control_id, keys, y, height):
        variants(d, control_id, keys, CONTENT_X, y, CONTENT_WIDTH, height)

    every_mode = [('Install', INSTALL_MODE), ('Upgrade', UPGRADE_MODE), ('Repair', REPAIR_MODE),
                  ('Remove', REMOVE_MODE)]
    def per_mode(prefix):
        return [(mode, condition, prefix + mode) for mode, condition in every_mode]
    not_upgrade = f'NOT ({UPGRADE_MODE})'

    d = dialog('WelcomeDlg')
    button(d, 'Install', f'[{PRIMARY_BUTTON_PROPERTY}]', BUTTON_X[0], [('EndDialog', 'Return', '1')],
           default=True)
    button(d, 'Cancel', ui_string('Cancel'), BUTTON_X[1], [('EndDialog', 'Exit', '1')], cancel=True)
    page(d, per_mode('WelcomeTitle')[:2])
    body(d, 'Body', per_mode('WelcomeBody')[:2], BODY_Y, 84)
    styled(d, 'Location', f'{ui_string("InstallLocation")}\n[INSTALLDIR]', 'SuiMuted', CONTENT_X, 156,
           CONTENT_WIDTH, 34)

    # Reopening the installed MSI: repair or remove. Repair needs no event,
    # the execute sequence sets REINSTALL itself.
    d = dialog('MaintenanceDlg')
    button(d, 'Repair', ui_string('Repair'), BUTTON_X[0], [('EndDialog', 'Return', '1')], default=True)
    button(d, 'Remove', ui_string('Remove'), BUTTON_X[1], [
        (f'[{REMOVING_PROPERTY}]', '1', '1'), ('Remove', 'ALL', '1'), ('EndDialog', 'Return', '1')])
    button(d, 'Cancel', ui_string('Cancel'), BUTTON_X[2], [('EndDialog', 'Exit', '1')], cancel=True)
    page(d, [('', None, 'MaintenanceTitle')])
    body(d, 'Body', [('', None, 'MaintenanceBody')], BODY_Y, 124)

    d = dialog('ProgressDlg', Modeless='yes')
    button(d, 'Cancel', ui_string('Cancel'), BUTTON_X[0], [('SpawnDialog', 'CancelDlg', '1')],
           default=True, cancel=True)
    bar_rect = (CONTENT_X, 88, CONTENT_WIDTH, 12)
    page(d, per_mode('ProgressTitle'), hole=bar_rect)
    body(d, 'Body', [('', None, 'ProgressBody')], BODY_Y, 14)
    x, y, w, h = bar_rect
    bar = node(d, 'Control', Id='ProgressBar', Type='ProgressBar', X=x, Y=y, Width=w, Height=h, Text='Progress')
    node(bar, 'Subscribe', Event='SetProgress', Attribute='Progress')

    # Asked when Cancel is pressed during progress. No is the safe default.
    d = dialog('CancelDlg', width=290, height=110)
    button(d, 'No', ui_string('No'), 200, [('EndDialog', 'Return', '1')], y=80, width=72,
           default=True, cancel=True)
    button(d, 'Yes', ui_string('Yes'), 120, [('EndDialog', 'Exit', '1')], y=80, width=72)
    variants(d, 'Body', [('', not_upgrade, 'CancelConfirm'), ('Upgrade', UPGRADE_MODE, 'CancelConfirmUpgrade')],
             20, 15, 250, 50)

    # Windows Installer shows the dialog named FilesInUse when files it must
    # replace are open, and fills the list box itself.
    d = dialog('FilesInUse')
    button(d, 'Retry', ui_string('Retry'), BUTTON_X[0], [('EndDialog', 'Retry', '1')], default=True)
    button(d, 'Ignore', ui_string('Ignore'), BUTTON_X[1], [('EndDialog', 'Ignore', '1')])
    button(d, 'Exit', ui_string('Cancel'), BUTTON_X[2], [('EndDialog', 'Exit', '1')], cancel=True)
    list_rect = (CONTENT_X, 122, CONTENT_WIDTH, 66)
    x, y, w, h = list_rect
    node(d, 'Control', Id='List', Type='ListBox', X=x, Y=y, Width=w, Height=h, Property='FileInUseProcess',
         Sunken='yes')
    page(d, [('', None, 'FilesInUseTitle')], hole=list_rect)
    body(d, 'Body', [('', None, 'FilesInUseBody')], BODY_Y, 50)

    # Setup never changes default apps; Windows lets only the user choose
    # them. The unchecked box offers the Settings page where that happens.
    open_apps = f'{OPEN_DEFAULT_APPS_PROPERTY} = "1" AND NOT {REMOVING_PROPERTY}'
    launch = f'{LAUNCH_APP_PROPERTY} = "1" AND NOT {REMOVING_PROPERTY}'
    d = dialog('ExitDlg')
    button(d, 'Finish', ui_string('Finish'), BUTTON_X[0], [
        ('DoAction', SET_EXPLORER_ACTION, open_apps), ('DoAction', OPEN_DEFAULT_APPS_ACTION, open_apps),
        ('DoAction', LAUNCH_APP_ACTION, launch), ('EndDialog', 'Return', '1')], default=True, cancel=True)
    checkbox(d, 'LaunchApp', LAUNCH_APP_PROPERTY, ui_string('LaunchApp'), 200)
    checkbox(d, 'OpenDefaultApps', OPEN_DEFAULT_APPS_PROPERTY, ui_string('OpenDefaultApps'), 216)
    page(d, per_mode('ExitTitle'))
    body(d, 'Body', [('', f'NOT ({REMOVE_MODE})', 'ExitBody')], BODY_Y, 124)
    # The app keeps its settings and reading history in the roaming profile
    # (directories::ProjectDirs data_dir); uninstall never deletes them.
    body(d, 'BodyRemove', [('', REMOVE_MODE, 'ExitBodyRemove')], BODY_Y, 40)
    styled(d, 'DataFolder', '[AppDataFolder]SuiSuiView', 'SuiMuted', CONTENT_X, 110, CONTENT_WIDTH, 30,
           REMOVE_MODE)

    d = dialog('UserExitDlg')
    button(d, 'Close', ui_string('Close'), BUTTON_X[0], [('EndDialog', 'Return', '1')], default=True,
           cancel=True)
    page(d, per_mode('CancelledTitle'))
    body(d, 'Body', [('Install', INSTALL_MODE, 'CancelledBodyInstall'),
                     ('Upgrade', UPGRADE_MODE, 'CancelledBodyUpgrade'),
                     ('Kept', 'Installed', 'CancelledBodyKept')], BODY_Y, 124)

    d = dialog('FatalErrorDlg')
    button(d, 'Close', ui_string('Close'), BUTTON_X[0], [('EndDialog', 'Return', '1')], default=True,
           cancel=True)
    page(d, [('', None, 'ErrorTitle')])
    # A newer installed version stops setup at LaunchConditions: nothing was
    # changed and the message box already said why, so no log hint.
    downgrade = 'WIX_DOWNGRADE_DETECTED'
    body(d, 'Body', [('', f'NOT ({UPGRADE_MODE}) AND NOT {downgrade}', 'ErrorBody'),
                     ('Upgrade', f'({UPGRADE_MODE}) AND NOT {downgrade}', 'ErrorBodyUpgrade'),
                     ('Downgrade', downgrade, 'ErrorBodyDowngrade')], BODY_Y, 50)
    text(d, 'LogHint', ui_string('ErrorLog'), CONTENT_X, 122, CONTENT_WIDTH, 26, hide=downgrade)
    styled(d, 'LogCommand', 'msiexec /i "[OriginalDatabase]" /l*v "[TempFolder]suisuiview-setup.log"',
           'SuiMuted', CONTENT_X, 150, CONTENT_WIDTH, 40, f'NOT {downgrade}')

    node(seq, 'Show', Dialog='MaintenanceDlg', Sequence=1296).text = 'Installed AND NOT REMOVE'
    node(seq, 'Show', Dialog='WelcomeDlg', Sequence=1297).text = 'NOT Installed'
    node(seq, 'Show', Dialog='ProgressDlg', Sequence=1299).text = '1'
    node(seq, 'Show', Dialog='ExitDlg', OnExit='success').text = '1'
    node(seq, 'Show', Dialog='UserExitDlg', OnExit='cancel').text = '1'
    node(seq, 'Show', Dialog='FatalErrorDlg', OnExit='error').text = '1'


def parse_idt(text: str) -> list[dict[str, str]]:
    """Parse `msiinfo export` IDT text into row dictionaries."""
    lines = text.splitlines()
    if len(lines) < 3:
        raise RuntimeError('Malformed IDT export: missing header')
    columns = lines[0].split('\t')
    expected_tabs = len(columns) - 1
    rows: list[dict[str, str]] = []
    buf = ''
    for line in lines[3:]:
        if not buf and not line:
            continue
        buf = line if not buf else buf + '\n' + line
        tabs = buf.count('\t')
        if tabs < expected_tabs:
            continue
        if tabs > expected_tabs:
            raise RuntimeError(f'Malformed IDT row: expected {len(columns)} columns')
        rows.append(dict(zip(columns, buf.split('\t'))))
        buf = ''
    if buf:
        raise RuntimeError('Malformed IDT export: truncated row')
    return rows


def validate_ui_tables(dialogs: list[dict[str, str]], controls: list[dict[str, str]]) -> None:
    """Enforce Windows Installer ICE20/ICE23 dialog focus and Control_Next invariants."""
    if not dialogs:
        raise RuntimeError('MSI defines no UI dialogs')
    by_dialog: dict[str, dict[str, dict[str, str]]] = {}
    for row in controls:
        by_dialog.setdefault(row['Dialog_'], {})[row['Control']] = row
    for dlg in dialogs:
        name = dlg['Dialog']
        dlg_controls = by_dialog.get(name, {})
        first = dlg.get('Control_First', '')
        default = dlg.get('Control_Default', '')
        cancel = dlg.get('Control_Cancel', '')
        for field, cid in (('Control_First', first), ('Control_Default', default), ('Control_Cancel', cancel)):
            if not cid or cid not in dlg_controls:
                raise RuntimeError(f'Dialog {name} has missing or unknown {field}: {cid!r}')
        if dlg_controls[first]['Type'] in NON_TABBABLE_CONTROL_TYPES:
            raise RuntimeError(f'Dialog {name} Control_First {first!r} is non-interactive ({dlg_controls[first]["Type"]})')
        if dlg_controls[default]['Type'] != 'PushButton':
            raise RuntimeError(f'Dialog {name} Control_Default {default!r} must be a PushButton')
        if dlg_controls[cancel]['Type'] != 'PushButton':
            raise RuntimeError(f'Dialog {name} Control_Cancel {cancel!r} must be a PushButton')
        interactive = {cid for cid, row in dlg_controls.items()
                       if row['Type'] not in NON_TABBABLE_CONTROL_TYPES}
        linked = {cid: row['Control_Next'] for cid, row in dlg_controls.items() if row.get('Control_Next')}
        for cid, nxt in linked.items():
            if cid not in interactive:
                raise RuntimeError(f'Dialog {name} non-interactive control {cid!r} has Control_Next={nxt!r}')
            if nxt not in interactive:
                raise RuntimeError(f'Dialog {name} control {cid!r} has invalid Control_Next={nxt!r}')
        if len(interactive) > 1:
            if set(linked) != interactive:
                raise RuntimeError(
                    f'Dialog {name} has interactive controls missing Control_Next: {sorted(interactive - set(linked))}'
                )
            cur = first
            seen: set[str] = set()
            while cur not in seen:
                seen.add(cur)
                cur = linked[cur]
            if cur != first or seen != interactive:
                raise RuntimeError(
                    f'Dialog {name} Control_Next pointers do not form a single loop through {first!r}'
                )
        else:
            if linked and linked != {first: first}:
                raise RuntimeError(f'Dialog {name} single-control Control_Next is invalid: {linked!r}')


def add_korean_text(msi: Path) -> None:
    """Switch the string pool to code page 949 and store the Korean UI text."""
    targets = korean_targets()
    with tempfile.TemporaryDirectory(prefix='msi-codepage-', dir=msi.parent) as temp:
        idt = Path(temp) / 'codepage.idt'
        # libmsi's import reads an empty column line, '<codepage>\t_ForceCodepage'
        # as the type line and an empty label line as a code page change.
        idt.write_bytes(f'\r\n{DATABASE_CODEPAGE}\t_ForceCodepage\r\n\r\n'.encode('ascii'))
        subprocess.run(['msibuild', str(msi), '-i', str(idt)], check=True)
    # Target and FaceName are not key columns, so these updates keep the
    # row order.
    sql(msi, *(f'UPDATE `CustomAction` SET `Target` = {sql_string(korean)} WHERE `Action` = {sql_string(action)}'
               for action, korean in targets.items()),
        f'UPDATE `TextStyle` SET `FaceName` = {sql_string(KOREAN_FONT)} '
        f'WHERE `FaceName` = {sql_string(KOREAN_FONT_PLACEHOLDER)}')
    # msiinfo exports UTF-8 whatever the database code page is; this export
    # ends with a NUL byte.
    codepage = subprocess.check_output(['msiinfo', 'export', str(msi), '_ForceCodepage'],
                                       text=True).replace('\0', '').split()
    stored = {row['Action']: row['Target'] for row in export_table(msi, 'CustomAction')
              if row['Action'] in targets}
    faces = {row['TextStyle']: row['FaceName'] for row in export_table(msi, 'TextStyle')}
    if (codepage != [str(DATABASE_CODEPAGE), '_ForceCodepage'] or stored != targets
            or faces != {f'{style}{suffix}': face for style in ('SuiNormal', 'SuiTitle', 'SuiMuted')
                         for suffix, face in (('', 'Segoe UI'), ('Ko', KOREAN_FONT))}):
        raise RuntimeError('Korean UI text did not survive the code page change')


def add_files_in_use_list(msi: Path) -> None:
    """Finish the FilesInUse list box that wixl 0.106 leaves out of tab order.

    Windows Installer fills the ListBox table with the programs that hold
    files open, so the table must exist even though it ships empty. wixl
    chains only buttons and check boxes, so the list box joins the loop
    after the last button.
    """
    if 'ListBox' not in subprocess.check_output(['msiinfo', 'tables', str(msi)], text=True).split():
        # The import adds _Tables and _Columns rows keyed by these names; give
        # the names pool ids first, for the reason insert_rows() explains.
        names = ['ListBox', 'Property', 'Order', 'Value', 'Text']
        sql(msi, 'CREATE TABLE `SuiStringPool` (`Value` CHAR(255) NOT NULL PRIMARY KEY `Value`)',
            *(f'INSERT INTO `SuiStringPool` (`Value`) VALUES ({sql_string(n)})' for n in names))
        with tempfile.TemporaryDirectory(prefix='msi-listbox-', dir=msi.parent) as temp:
            idt = Path(temp) / 'ListBox.idt'
            idt.write_bytes(b'Property\tOrder\tValue\tText\r\ns72\ti2\ts64\tL64\r\nListBox\tProperty\tOrder\r\n')
            subprocess.run(['msibuild', str(msi), '-i', str(idt)], check=True)
        sql(msi, 'DROP TABLE `SuiStringPool`')
    sql(msi, "UPDATE `Control` SET `Control_Next` = 'List' WHERE `Dialog_` = 'FilesInUse' AND `Control` = 'Exit'",
        "UPDATE `Control` SET `Control_Next` = 'Retry' WHERE `Dialog_` = 'FilesInUse' AND `Control` = 'List'")


def export_table(msi: Path, table: str) -> list[dict[str, str]]:
    raw = subprocess.check_output(['msiinfo', 'export', str(msi), table])
    return parse_idt(raw.decode('utf-8'))


# CustomAction.Type as Windows Installer runs it. 226 = EXE with a working
# directory (34) + asynchronous, no wait (192); 51 = set a property.
EXPECTED_CUSTOM_ACTION_TYPES = {LAUNCH_APP_ACTION: 226, SET_INSTALL_LOCATION_ACTION: 51}
# Base types that run a DLL or script from the package: DLL 1/17, JScript
# 5/21/37/53, VBScript 6/22/38/54. Smart App Control blocks such unsigned code
# inside msiexec; a blocked cleanup DLL once stopped uninstall (error 1723) and
# later left registry values behind (issue #3).
PACKAGED_CODE_TYPES = frozenset({1, 17, 5, 21, 37, 53, 6, 22, 38, 54})


def check_custom_action_types(rows: list[dict[str, str]]) -> None:
    """The compiled types, not only the WiX attributes, must be the reviewed ones."""
    types = {row['Action']: int(row['Type']) for row in rows}
    for action, expected in EXPECTED_CUSTOM_ACTION_TYPES.items():
        if types.get(action) != expected:
            raise RuntimeError(f'CustomAction {action} has Type {types.get(action)}, expected {expected}')
    packaged = sorted(action for action, kind in types.items() if kind & 0x3F in PACKAGED_CODE_TYPES)
    if packaged:
        raise RuntimeError(f'Custom actions run code from the package: {packaged}')


def verify_custom_action_types(msi: Path) -> None:
    check_custom_action_types(export_table(msi, 'CustomAction'))


def verify_ui_dialogs(msi: Path) -> None:
    validate_ui_tables(export_table(msi, 'Dialog'), export_table(msi, 'Control'))


def type_component(extension: str) -> str:
    return 'Type_' + extension[1:]


def remembered_choices(defaults: set[str]) -> tuple[list[tuple[str, str, str]], dict[str, str]]:
    """Registry searches and component conditions that keep types turned off.

    The app turns a file type (or everything) off by deleting its registration.
    An upgrade installs the package again, which used to register every default
    type once more. Each default registration is therefore its own component,
    installed unless an earlier setup offered it (OFFERED_KEY) and it is gone
    now. A default type that is new in this version was never offered, so an
    upgrade still adds it. Versions up to 1.2.3 left no OFFERED_KEY: the first
    upgrade from them registers every default type, as it did before.

    Returns (property, key, value name) searches and conditions by component.
    """
    searches = [('SUI_OFFERED_APP', OFFERED_KEY, OFFERED_APP), ('SUI_HAS_APP', REGISTERED_APPS, APP_ID)]
    app_wanted = '(NOT SUI_OFFERED_APP OR SUI_HAS_APP)'
    conditions = {'DefaultApps': app_wanted}
    for extension in sorted(defaults):
        suffix = extension[1:].upper()
        searches += [(f'SUI_OFFERED_{suffix}_TYPE', OFFERED_KEY, extension),
                     (f'SUI_HAS_{suffix}_TYPE', CAPABILITIES + r'\FileAssociations', extension)]
        conditions[type_component(extension)] = (
            f'{app_wanted} AND (NOT SUI_OFFERED_{suffix}_TYPE OR SUI_HAS_{suffix}_TYPE)')
    return searches, conditions


def make_xml(payload: Path, manifest: dict, version: str, destination: Path) -> tuple[str, list[tuple[str, str]]]:
    if not re.fullmatch(r'\d+\.\d+\.\d+', version):
        raise ValueError('MSI requires a three-part numeric version')
    major, minor, build = map(int, version.split('.'))
    if major > 255 or minor > 255 or build > 65535:
        raise ValueError('Version exceeds Windows Installer limits')
    product_code = guid('product:' + version)
    payload_manifest = payload / 'release-manifest.json'
    payload_metadata = json.loads(payload_manifest.read_text(encoding='utf-8')) if payload_manifest.exists() else {'version': version}
    executable_version = payload_metadata.get('executable_file_version', payload_metadata['version'] + '.0')
    if not re.fullmatch(r'\d+\.\d+\.\d+\.\d+', executable_version):
        raise ValueError('Invalid executable resource version')
    wix = ET.Element('Wix', xmlns='http://schemas.microsoft.com/wix/2006/wi')
    product = node(wix, 'Product', Id=product_code, Name='SuiSuiView', Language='1033',
                   Version=version, Manufacturer='BK927', UpgradeCode=UPGRADE_CODE)
    node(product, 'Package', Id='*', InstallerVersion='500', Compressed='yes', InstallScope='perUser',
         Description='SuiSuiView Windows x64', Manufacturer='BK927')
    node(product, 'MajorUpgrade', DowngradeErrorMessage=ui_string('Downgrade'))
    node(product, 'MediaTemplate', EmbedCab='yes')
    node(product, 'Property', Id='ARPNOMODIFY', Value='1')
    node(product, 'Property', Id='ARPURLINFOABOUT', Value=HOME_URL)
    node(product, 'Property', Id='ARPHELPLINK', Value=HOME_URL + '/issues')
    # There is no automatic updater; this is where new versions appear.
    node(product, 'Property', Id='ARPURLUPDATEINFO', Value=HOME_URL + '/releases/latest')
    # Settings > Apps shows the app's own icon for the installed entry.
    node(product, 'Icon', Id=ARP_ICON, SourceFile=str(APP_ICON))
    node(product, 'Property', Id='ARPPRODUCTICON', Value=ARP_ICON)
    node(product, 'Binary', Id=BAND_BINARY, SourceFile=str(INSTALLER_ART / 'band.bmp'))
    node(product, 'Binary', Id=WHITE_BINARY, SourceFile=str(INSTALLER_ART / 'white.bmp'))
    node(product, 'Condition', Message=ui_string('Need64Bit')).text = 'VersionNT64'
    node(product, 'Condition', Message=ui_string('PerUserOnly')).text = 'NOT ALLUSERS'
    root = node(product, 'Directory', Id='TARGETDIR', Name='SourceDir')
    local = node(root, 'Directory', Id='LocalAppDataFolder')
    programs = node(local, 'Directory', Id='UserProgramsDir', Name='Programs')
    install = node(programs, 'Directory', Id='INSTALLDIR', Name='SuiSuiView')
    menu = node(node(root, 'Directory', Id='ProgramMenuFolder'), 'Directory', Id='MenuDir', Name='SuiSuiView')
    feature = node(product, 'Feature', Id=FEATURE_ID, Title='SuiSuiView', Level='1')
    directories = {'': install}
    def directory(relative):
        if relative not in directories:
            path = Path(relative)
            directories[relative] = node(directory(path.parent.as_posix() if path.parent != Path('.') else ''),
                                         'Directory', Id=identity('dir', relative), Name=path.name)
        return directories[relative]
    for file in sorted(payload.rglob('*')):
        if not file.is_file():
            continue
        relative = file.relative_to(payload).as_posix()
        parent = file.parent.relative_to(payload).as_posix()
        comp_id = identity('cmp', relative)
        component = node(directory('' if parent == '.' else parent), 'Component', Id=comp_id,
                         Guid=guid('file:' + relative), Win64='yes')
        # wixl does not harvest PE version resources. Without this, Windows sees
        # the installed EXE as newer than the unversioned MSI row and omits it
        # after removing the old product during a transactional upgrade.
        version_attrs = {'DefaultVersion': executable_version} if relative == 'suisuiview.exe' else {}
        node(component, 'File', Id=identity('file', relative), Source=str(file), Name=file.name, KeyPath='no', **version_attrs)
        # ICE38: components below a user's profile need a HKCU key path so
        # Windows Installer tracks each user's installation independently.
        node(component, 'RegistryValue', Id=identity('key', relative), Root='HKCU',
             Key=INSTALLER_KEY + r'\Components', Name=comp_id, Type='integer', Value='1', KeyPath='yes')
        node(feature, 'ComponentRef', Id=comp_id)
    index = 0
    def reg(component, key, name, value, key_path=False):
        nonlocal index
        index += 1
        attrs = dict(Id=f'reg{index}', Root='HKCU', Key=key, Type='string', Value=value)
        if name:
            attrs['Name'] = name
        if key_path:
            attrs['KeyPath'] = 'yes'
        node(component, 'RegistryValue', **attrs)
    def registration(component_id, guid_name):
        component = node(install, 'Component', Id=component_id, Guid=guid(guid_name), Win64='yes')
        node(feature, 'ComponentRef', Id=component_id)
        return component
    always = registration('Registration', 'registration')
    reg(always, INSTALLER_KEY, 'InstallLocation', '[INSTALLDIR]', True)
    reg(always, INSTALLER_KEY, 'ProductVersion', version)
    reg(always, INSTALLER_KEY, 'ProductCode', product_code)
    # The app deletes these registrations when the user turns them off, so
    # their key paths are values only setup touches.
    apps = registration('DefaultApps', 'default-apps')
    reg(apps, INSTALLER_KEY + r'\Components', 'DefaultApps', '1', True)
    reg(apps, CAPABILITIES, 'ApplicationName', 'SuiSuiView')
    reg(apps, CAPABILITIES, 'ApplicationDescription', 'Image and comic viewer')
    reg(apps, CAPABILITIES, 'ApplicationIcon', '"[INSTALLDIR]suisuiview.exe",0')
    reg(apps, CAPABILITIES, 'OwnedExecutable', '[INSTALLDIR]suisuiview.exe')
    reg(apps, REGISTERED_APPS, APP_ID, CAPABILITIES)
    reg(always, OFFERED_KEY, OFFERED_APP, '1')
    known = set(manifest['known_extensions'])
    defaults = set(manifest['default_extensions'])
    # Generic archives (ZIP, 7Z, RAR) stay opt-in; many of them are not comics.
    if not defaults <= known or {'.zip', '.7z', '.rar'} & defaults or '.cbz' not in defaults:
        raise ValueError('Unexpected verified file association defaults')
    cleanup = []
    for extension in sorted(known):
        if not re.fullmatch(r'\.[a-z0-9_]+', extension):
            raise ValueError('Invalid file extension in validated manifest')
        prog_id = APP_ID + extension
        class_key = 'Software\\Classes\\' + prog_id
        # Cleanup covers dynamically selected formats too, without touching
        # portable registrations or another application's OpenWith entry.
        cleanup.append((class_key, '-'))
        # Written for every known type, on or off, so that uninstall removes
        # it without running any code. Windows lists a type only while its
        # ProgID exists; the app creates and deletes that key.
        reg(always, rf'Software\Classes\{extension}\OpenWithProgids', prog_id, '')
        if extension not in defaults:
            continue
        reg(always, OFFERED_KEY, extension, '1')
        kind = registration(type_component(extension), 'type:' + extension)
        reg(kind, INSTALLER_KEY + r'\Components', type_component(extension), '1', True)
        reg(kind, CAPABILITIES + r'\FileAssociations', extension, prog_id)
        reg(kind, class_key, '', f'SuiSuiView {extension[1:]} file')
        reg(kind, class_key, 'FriendlyTypeName', f'SuiSuiView {extension[1:]} file')
        reg(kind, class_key + r'\DefaultIcon', '', '"[INSTALLDIR]suisuiview.exe",0')
        reg(kind, class_key + r'\shell\open\command', '', '"[INSTALLDIR]suisuiview.exe" "%1"')
    cleanup.extend([(CAPABILITIES.rsplit('\\', 1)[0], '-'), (INSTALLER_KEY, '-')])
    shortcut = node(menu, 'Component', Id='StartMenu', Guid=guid('start-menu'), Win64='yes')
    node(feature, 'ComponentRef', Id='StartMenu')
    node(shortcut, 'Shortcut', Id='Launch', Name='SuiSuiView', Target='[INSTALLDIR]suisuiview.exe',
         WorkingDirectory='INSTALLDIR')
    node(shortcut, 'RegistryValue', Root='HKCU', Key=INSTALLER_KEY, Name='StartMenu', Value='1', Type='integer', KeyPath='yes')
    node(shortcut, 'RemoveFolder', Id='RemoveMenu', On='uninstall')
    node(product, 'CustomAction', Id=SET_EXPLORER_ACTION, Property=EXPLORER_PROPERTY,
         Value='[WindowsFolder]explorer.exe')
    node(product, 'CustomAction', Id=OPEN_DEFAULT_APPS_ACTION, Property=EXPLORER_PROPERTY,
         ExeCommand=DEFAULT_APPS_URI, Return='asyncNoWait')
    node(product, 'UIRef', Id='SuiSuiViewUI')
    add_ui(product, node(wix, 'Fragment'))
    ET.indent(wix)
    ET.ElementTree(wix).write(destination, encoding='utf-8', xml_declaration=True)
    return product_code, cleanup


def build(payload: Path, associations: dict, version: str, output: Path, fail=False):
    xml = output.with_suffix('.wxs')
    product_code, cleanup = make_xml(payload, associations, version, xml)
    searches, conditions = remembered_choices(set(associations['default_extensions']))
    # Enable wixl's UI table support with first-party empty extension entrypoints;
    # do not import its MS-RL dialogs, strings, bitmaps or DLLs into our MSI.
    with tempfile.TemporaryDirectory(prefix='msi-ui-', dir=output.parent) as temp:
        ext = Path(temp) / 'ui'
        ext.mkdir()
        for name in ('Common', 'CancelDlg'):
            (ext / f'{name}.wxs').write_text('<Wix xmlns="http://schemas.microsoft.com/wix/2006/wi"><Fragment /></Wix>')
        subprocess.run(['wixl', '--ext', 'ui', '--extdir', temp, '-a', 'x64', '-o', str(output), str(xml)], check=True)
    # Remove the previous version in its own transaction, right after
    # InstallValidate and before this install's transaction starts (WiX's
    # default). Rolling back a removal inside the transaction cannot restore
    # Windows Installer's own records for a per-user product installed by a
    # standard user, so a failed upgrade used to keep the files but lose the
    # registration. A failed or cancelled upgrade now leaves no installation;
    # user data stays and installing again restores the app.
    sql(output,
        'UPDATE `InstallExecuteSequence` SET `Sequence` = 1401 WHERE `Action` = \'RemoveExistingProducts\'',
        # Every version uses the same fixed per-user location and owned
        # namespace. Preserve app-selected optional associations while
        # replacing the product; final uninstall still removes all entries
        # owned by the installed edition.
        "UPDATE `InstallExecuteSequence` SET `Condition` = 'NOT UPGRADINGPRODUCTCODE' "
        "WHERE `Action` = 'RemoveRegistryValues'",
        *(f'UPDATE `Component` SET `Condition` = {sql_string(condition)} WHERE `Component` = {sql_string(component)}'
          for component, condition in conditions.items()),
        # The UI sequence runs the searches; the execute sequence gets the
        # results only through secure properties.
        'UPDATE `Property` SET `Value` = '
        + sql_string(';'.join(['WIX_DOWNGRADE_DETECTED', 'WIX_UPGRADE_DETECTED', *(name for name, _, _ in searches)]))
        + " WHERE `Property` = 'SecureCustomProperties'")
    rows: list[tuple[str, dict[str, str | int]]] = []
    # Reopening the same-version MSI performs a real repair, including missing
    # files, without requiring the user to know msiexec's /fa option.
    for action, prop, value, sequence in [
        ('RepairInstalledMode', 'REINSTALLMODE', 'amus', 750),
        ('RepairInstalledFiles', 'REINSTALL', 'ALL', 751),
    ]:
        rows.append(('CustomAction', {'Action': action, 'Type': 51, 'Source': prop, 'Target': value}))
        rows.append(('InstallExecuteSequence', {'Action': action, 'Sequence': sequence,
                                                'Condition': 'Installed AND NOT REMOVE AND NOT ' + prop}))
    # Registry table "-" rows remove only our dedicated subtrees on uninstall.
    for index, (key, name) in enumerate(cleanup):
        rows.append(('Registry', {'Registry': f'cleanup{index}', 'Root': 1, 'Key': key, 'Name': name,
                                  'Component_': 'Registration'}))
    # Type 18 = raw registry value (2) from the 64-bit view (16).
    for index, (name, key, value) in enumerate(searches):
        rows.append(('AppSearch', {'Property': name, 'Signature_': f'SuiSearch{index}'}))
        rows.append(('RegLocator', {'Signature_': f'SuiSearch{index}', 'Root': 1, 'Key': key, 'Name': value,
                                    'Type': 18}))
    for sequence in ('InstallUISequence', 'InstallExecuteSequence'):
        rows.append((sequence, {'Action': 'AppSearch', 'Sequence': 50}))
    # The installed-apps entry shows the folder only if this property is set.
    rows.append(('CustomAction', {'Action': SET_INSTALL_LOCATION_ACTION, 'Type': 51,
                                  'Source': 'ARPINSTALLLOCATION', 'Target': '[INSTALLDIR]'}))
    rows.append(('InstallExecuteSequence', {'Action': SET_INSTALL_LOCATION_ACTION, 'Sequence': 1010}))
    # wixl writes EXE actions only from a property or a file key; type 226 runs
    # a quoted command line in INSTALLDIR, asynchronously, ignoring failures.
    rows.append(('CustomAction', {'Action': LAUNCH_APP_ACTION, 'Type': 226, 'Source': 'INSTALLDIR',
                                  'Target': '"[INSTALLDIR]suisuiview.exe"'}))
    if fail:
        # Run the install script first, so the new files and registry values
        # are really written before the failure and the rollback has to undo
        # them. Without it the script would only run at InstallFinalize.
        rows.append(('InstallExecuteSequence', {'Action': 'InstallExecute', 'Condition': 'NOT Installed',
                                                'Sequence': 6498}))
        rows.append(('CustomAction', {'Action': 'TestRollbackFailure', 'Type': 19,
                                      'Target': 'Intentional disposable-runner rollback test'}))
        rows.append(('InstallExecuteSequence', {'Action': 'TestRollbackFailure', 'Condition': 'NOT Installed',
                                                'Sequence': 6499}))
    insert_rows(output, rows)
    add_files_in_use_list(output)
    add_korean_text(output)
    # Validate UI dialog focus/tab-loop tables before extraction so wixl
    # Control_First / Control_Next regressions (MSI error 2834) fail fast.
    verify_ui_dialogs(output)
    verify_custom_action_types(output)
    # Extracting the MSI and comparing every payload byte catches missing CAB
    # entries and accidental harvest omissions before the Windows install job.
    with tempfile.TemporaryDirectory(prefix='msi-extract-', dir=output.parent) as temp:
        subprocess.run(['msiextract', '-C', temp, str(output)], check=True, stdout=subprocess.DEVNULL)
        verify_payload(payload, Path(temp))
    xml.unlink()
    return product_code


def verify_archive_worker(payload: Path, manifest: dict) -> None:
    """The RAR worker beside suisuiview.exe must be the tested one."""
    worker = payload / manifest['archive_worker']
    if (Path(manifest['archive_worker']).name != manifest['archive_worker']
            or hashlib.sha256(worker.read_bytes()).hexdigest() != manifest['archive_worker_sha256']):
        raise ValueError('Archive worker differs from the tested worker')


def verify_payload(payload: Path, extracted: Path) -> None:
    roots = list(extracted.rglob('suisuiview.exe'))
    if len(roots) != 1:
        raise RuntimeError('Expected exactly one extracted application')
    installed = roots[0].parent
    expected = {p.relative_to(payload) for p in payload.rglob('*') if p.is_file()}
    actual = {p.relative_to(installed) for p in installed.rglob('*') if p.is_file()}
    if actual != expected:
        raise RuntimeError('MSI file list differs from ZIP payload')
    for relative in expected:
        if (payload / relative).read_bytes() != (installed / relative).read_bytes():
            raise RuntimeError(f'MSI payload differs: {relative}')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--zip', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--test-fixtures', type=Path)
    args = parser.parse_args()
    if subprocess.check_output(['wixl', '--version'], text=True).strip() != '0.106':
        raise RuntimeError('Use pinned wixl 0.106')
    args.output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='msi-stage-', dir=args.output.resolve()) as temp:
        stage = Path(temp)
        with zipfile.ZipFile(args.zip) as archive:
            for info in archive.infolist():
                path = Path(info.filename)
                if path.is_absolute() or '..' in path.parts or '\\' in info.filename or ':' in info.filename:
                    raise ValueError('Unsafe ZIP path')
            archive.extractall(stage)
        roots = list(stage.iterdir())
        if len(roots) != 1 or not roots[0].is_dir():
            raise ValueError('Expected exactly one payload directory')
        payload = roots[0]
        manifest = json.loads((payload / 'release-manifest.json').read_text())
        receipt = json.loads((payload / 'build-receipt.json').read_text(encoding='utf-8-sig'))
        if receipt['commit'] != manifest['commit'] or receipt['regression_tests'] != 'passed':
            raise ValueError('MSI input is not the validated build')
        exe_hash = hashlib.sha256((payload / 'suisuiview.exe').read_bytes()).hexdigest()
        if exe_hash != manifest['executable_sha256']:
            raise ValueError('MSI executable differs from tested executable')
        verify_archive_worker(payload, manifest)
        associations = json.loads((payload / 'file-associations.json').read_text())
        version = manifest['version']
        output = args.output.resolve() / f'SuiSuiView-{version}-windows-x64.msi'
        code = build(payload, associations, version, output)
        evidence = {'commit': manifest['commit'], 'version': version, 'product_code': code,
                    'upgrade_code': UPGRADE_CODE, 'installer': output.name, 'per_user': True,
                    'signed': False, 'payload_matches_zip': True, 'clean_pc_tested': False,
                    'sha256': hashlib.sha256(output.read_bytes()).hexdigest()}
        (args.output / 'msi-manifest.json').write_text(json.dumps(evidence, indent=2))
        if args.test_fixtures:
            args.test_fixtures.mkdir(parents=True, exist_ok=True)
            # Test versions are never release assets and share the UpgradeCode.
            major, minor, patch = map(int, version.split('.'))
            older = f'{major}.{minor-1}.0' if patch == 0 and minor else f'{major}.{minor}.{max(0, patch-1)}'
            if older == version and major:
                older = f'{major-1}.255.65535'
            if older == version:
                raise ValueError('No lower test version available')
            fixture_codes = {}
            for label, test_version, fail in [('older', older, False), ('rollback', f'{major}.{minor}.{patch+1}', True)]:
                fixture_payload = stage / f'fixture-{label}'
                shutil.copytree(payload, fixture_payload)
                # Different bytes and an extra file prove that replacement and
                # rollback happened, rather than merely retaining an untouched MSI.
                marker = f'MSI TEST FIXTURE: {label} {test_version}'
                with (fixture_payload / 'SOURCE.txt').open('a', encoding='utf-8') as file:
                    file.write('\n' + marker + '\n')
                (fixture_payload / 'msi-test-marker.txt').write_text(marker)
                fixture_codes[label] = build(fixture_payload, associations, test_version,
                    args.test_fixtures.resolve() / f'{label}.msi', fail=fail)
            (args.test_fixtures / 'versions.json').write_text(json.dumps(
                {'older': older, 'current': version, 'product_codes': fixture_codes}))


if __name__ == '__main__':
    main()
