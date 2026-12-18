cmake_minimum_required(VERSION 3.21)

# The app's version is the workspace version in Cargo.toml (the one release.sh bumps). Apple wants
# plain numbers, so a pre-release suffix (0.3.0-beta.1) is dropped for the bundle and project.
set(SERIKA_CARGO_TOML "${CMAKE_CURRENT_LIST_DIR}/../../Cargo.toml")
set(SERIKA_VERSION_FULL "0.0.0")
if(EXISTS "${SERIKA_CARGO_TOML}")
    file(STRINGS "${SERIKA_CARGO_TOML}" SERIKA_VERSION_LINE REGEX "^version = \"[^\"]+\"" LIMIT_COUNT 1)
    if(SERIKA_VERSION_LINE)
        string(REGEX REPLACE "^version = \"([^\"]+)\".*" "\\1" SERIKA_VERSION_FULL "${SERIKA_VERSION_LINE}")
    endif()
endif()
string(REGEX MATCH "^[0-9]+\\.[0-9]+\\.[0-9]+" SERIKA_VERSION "${SERIKA_VERSION_FULL}")
if(NOT SERIKA_VERSION)
    set(SERIKA_VERSION "0.0.0")
endif()

# Qt 6.8 runs on macOS 12 and newer. Set before project() so the compiler flags carry it.
if(NOT DEFINED CMAKE_OSX_DEPLOYMENT_TARGET)
    set(CMAKE_OSX_DEPLOYMENT_TARGET "12.0" CACHE STRING "Oldest macOS the app runs on")
endif()

project(serika-code VERSION ${SERIKA_VERSION} LANGUAGES CXX)
if(APPLE)
    # windowchrome_mac.mm talks to AppKit for the title bar.
    enable_language(OBJCXX)
endif()

set(CMAKE_CXX_STANDARD 17)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_AUTOMOC ON)

find_package(Qt6 REQUIRED COMPONENTS Quick QuickControls2 Network)

# Recent macOS SDKs no longer ship the long-deprecated AGL framework, but Qt 6.8's OpenGL
# wrapper still asks for it, so linking fails with "framework 'AGL' not found". Nothing here
# uses AGL; drop it from the wrapper's link list.
if(APPLE AND TARGET WrapOpenGL::WrapOpenGL)
    get_target_property(_serika_gl_libs WrapOpenGL::WrapOpenGL INTERFACE_LINK_LIBRARIES)
    if(_serika_gl_libs)
        list(FILTER _serika_gl_libs EXCLUDE REGEX "AGL")
        set_target_properties(WrapOpenGL::WrapOpenGL PROPERTIES INTERFACE_LINK_LIBRARIES "${_serika_gl_libs}")
    endif()
endif()

qt_standard_project_setup(REQUIRES 6.5)

file(GLOB SERIKA_QML RELATIVE ${CMAKE_CURRENT_SOURCE_DIR} CONFIGURE_DEPENDS qml/*.qml)
file(GLOB SERIKA_ICONS RELATIVE ${CMAKE_CURRENT_SOURCE_DIR} CONFIGURE_DEPENDS icons/*.svg)
# The macOS menu bar uses Qt.labs.platform. It lives outside qml/ and only macOS builds include
# it, so windeployqt and linuxdeploy (which scan qml/) do not ship that module and the Qt Widgets
# it pulls in. packaging/macos/build.sh scans mac/ as well.
if(APPLE)
    list(APPEND SERIKA_QML mac/MacMenuBar.qml)
endif()

# Keep every QML file next to the module's qmldir so Theme and Format resolve as singletons.
foreach(file ${SERIKA_QML})
    get_filename_component(name ${file} NAME)
    set_source_files_properties(${file} PROPERTIES QT_RESOURCE_ALIAS ${name})
endforeach()
set_source_files_properties(qml/Theme.qml qml/Format.qml PROPERTIES QT_QML_SINGLETON_TYPE TRUE)

qt_add_executable(serika-code
    src/main.cpp
    src/ipcclient.cpp
    src/ipcclient.h
    src/pilot.cpp
    src/pilot.h
    src/voice.cpp
    src/voice.h
    src/speech.cpp
    src/speech.h
    src/persona.cpp
    src/persona.h
    src/background.cpp
    src/background.h
    src/turnmodel.cpp
    src/turnmodel.h
    src/windowchrome.cpp
    src/windowchrome.h
)

qt_add_qml_module(serika-code
    URI SerikaCode
    VERSION 1.0
    QML_FILES ${SERIKA_QML}
    RESOURCES
        ${SERIKA_ICONS}
        fonts/Inter.ttf
        fonts/Outfit.ttf
        app/serika-code-16.png
        app/serika-code-32.png
        app/serika-code-48.png
        app/serika-code-64.png
        app/serika-code-128.png
        app/serika-code-256.png
)

# Explorer, the taskbar and shortcuts take the icon from the executable. Made by scripts/make_icon.py.
if(WIN32)
    enable_language(RC)
    target_sources(serika-code PRIVATE app/serika-code.rc)
endif()

target_link_libraries(serika-code PRIVATE Qt6::Quick Qt6::QuickControls2 Qt6::Network)

if(WIN32)
    target_link_libraries(serika-code PRIVATE dwmapi shell32)
endif()

if(WIN32)
    set_target_properties(serika-code PROPERTIES WIN32_EXECUTABLE TRUE)
endif()

if(APPLE)
    target_sources(serika-code PRIVATE src/windowchrome_mac.mm src/pilot_mac.mm)
    target_link_libraries(serika-code PRIVATE "-framework AppKit")

    # The Dock and Finder icon, built from the same PNGs as the Windows .ico.
    set(SERIKA_APP_ICONS ${CMAKE_CURRENT_SOURCE_DIR}/app)
    set(SERIKA_ICONSET ${CMAKE_CURRENT_BINARY_DIR}/serika-code.iconset)
    set(SERIKA_ICNS ${CMAKE_CURRENT_BINARY_DIR}/serika-code.icns)
    set(SERIKA_ICONSET_FILES
        "16 icon_16x16" "32 icon_16x16@2x" "32 icon_32x32" "64 icon_32x32@2x"
        "128 icon_128x128" "256 icon_128x128@2x" "256 icon_256x256" "512 icon_256x256@2x"
        "512 icon_512x512" "1024 icon_512x512@2x")
    set(SERIKA_ICONSET_COMMANDS)
    set(SERIKA_ICONSET_DEPENDS)
    foreach(entry ${SERIKA_ICONSET_FILES})
        separate_arguments(pair UNIX_COMMAND "${entry}")
        list(GET pair 0 size)
        list(GET pair 1 name)
        list(APPEND SERIKA_ICONSET_COMMANDS
            COMMAND ${CMAKE_COMMAND} -E copy ${SERIKA_APP_ICONS}/serika-code-${size}.png ${SERIKA_ICONSET}/${name}.png)
        list(APPEND SERIKA_ICONSET_DEPENDS ${SERIKA_APP_ICONS}/serika-code-${size}.png)
    endforeach()
    list(REMOVE_DUPLICATES SERIKA_ICONSET_DEPENDS)
    add_custom_command(
        OUTPUT ${SERIKA_ICNS}
        COMMAND ${CMAKE_COMMAND} -E rm -rf ${SERIKA_ICONSET}
        COMMAND ${CMAKE_COMMAND} -E make_directory ${SERIKA_ICONSET}
        ${SERIKA_ICONSET_COMMANDS}
        COMMAND iconutil --convert icns --output ${SERIKA_ICNS} ${SERIKA_ICONSET}
        DEPENDS ${SERIKA_ICONSET_DEPENDS}
        COMMENT "Building serika-code.icns"
        VERBATIM)
    set_source_files_properties(${SERIKA_ICNS} PROPERTIES MACOSX_PACKAGE_LOCATION Resources)
    target_sources(serika-code PRIVATE ${SERIKA_ICNS})

    string(TIMESTAMP SERIKA_YEAR "%Y")
    set_target_properties(serika-code PROPERTIES
        MACOSX_BUNDLE TRUE
        MACOSX_BUNDLE_INFO_PLIST ${CMAKE_CURRENT_SOURCE_DIR}/app/Info.plist.in
        MACOSX_BUNDLE_GUI_IDENTIFIER dev.serika.SerikaCode
        MACOSX_BUNDLE_BUNDLE_NAME "Serika Code"
        MACOSX_BUNDLE_BUNDLE_VERSION ${SERIKA_VERSION}
        MACOSX_BUNDLE_SHORT_VERSION_STRING ${SERIKA_VERSION}
        MACOSX_BUNDLE_ICON_FILE serika-code.icns
        MACOSX_BUNDLE_COPYRIGHT "Copyright ${SERIKA_YEAR} Serika. Apache-2.0."
        XCODE_ATTRIBUTE_PRODUCT_BUNDLE_IDENTIFIER dev.serika.SerikaCode)
endif()
