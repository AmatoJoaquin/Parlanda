# Parlanda

Voz, chat, cámara y pantalla compartida para un grupo de amigos, sin cuentas y sin servidor propio. Para Windows 10 y 11, hecha en Rust.

- Se entra con un código de 10 caracteres. No hay registro.
- Salas temporales y grupos permanentes, con subgrupos y administradores. Hasta 10 personas, o 50 en un grupo de Educación.
- Pantalla o ventana a 60 FPS con su sonido, codificada por la tarjeta de video.
- Cámara, chat privado temporal y voz privada con una persona.
- El chat vive solo en memoria: se borra al terminar.

## Privacidad y límites

- Los participantes se conectan entre sí con [iroh](https://www.iroh.computer/), con cifrado de extremo a extremo. Quienes comparten una sala pueden ver la dirección IP de los demás.
- Si la conexión directa no es posible, los datos cifrados pasan por los relays públicos de iroh. También se usan sus servicios para encontrar a los demás.
- El código es la llave de la sala: quien lo tenga puede entrar. Al sacar a alguien de un grupo, quien lo fundó puede además cambiar el código.
- **No tuvo una auditoría de seguridad independiente.** No la uses para algo donde una falla sea grave.

## Compilar

Hace falta Rust estable y Visual Studio Build Tools 2022 con C++ y CMake. Si CMake está en otra carpeta, define la variable de entorno `CMAKE`.

```
cargo test
cargo build --release --bin parlanda
```

El programa queda en `target\release\parlanda.exe`.

Las actualizaciones entre amigos solo se aceptan con la firma de quien publica. Una copia compilada por ti funciona, pero no se reparte sola. Para publicar tu propia versión, borra `assets/firma.pub` y ejecuta dos veces `cargo run --bin firmar`, compilando la app entre una y otra. La primera crea tu clave en `firma.key`: no la compartas ni la subas.

La app se llamaba antes DSLite. Ese nombre sigue en la carpeta de datos (`%APPDATA%\DSLite`), en la instalación y en los identificadores de red, para no cortar a quienes ya la usan.

## Licencia

[GPL-3.0](LICENSE). Las librerías que usa conservan las suyas: están en [LICENCIAS.txt](LICENCIAS.txt), que también va dentro del programa, en "Licencias". Al cambiar una librería hay que repetir `python assets/licencias.py`.
