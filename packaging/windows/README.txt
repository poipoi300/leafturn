Leafturn portable for Windows
=============================

Extract the ZIP to a writable folder. To open an empty reader, open a
terminal in that folder and run:

    .\lt-app.exe --portable --blank

To open a book directly, use a folder, CBZ, ZIP or supported image path:

    .\lt-app.exe --portable -- "C:\Books\My Comic.cbz"

Portable mode keeps settings.toml, library.sqlite and the thumbnail cache
beside lt-app.exe. Use --portable each time to use this profile.
Install the MSI for Open With integration.
