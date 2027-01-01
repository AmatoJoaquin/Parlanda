<div align="center">

<img src="assets/logo.svg" width="104" alt="Logo de Parlanda">

# Parlanda

**Voz, chat, cámara y pantalla compartida entre amigos.**<br>
Sin cuentas y sin servidor propio.

<a href="https://github.com/AmatoJoaquin/Parlanda/releases/latest/download/Parlanda.exe"><img src="assets/readme/descargar.svg" width="300" alt="Descargar Parlanda para Windows"></a>

<sub>Gratis · Windows 10 y 11 de 64 bits · No hace falta instalarla</sub>

<a href="https://amatojoaquin.github.io/Parlanda/"><b>Conócela y pruébala en la web</b></a> · <a href="https://github.com/AmatoJoaquin/Parlanda/releases/latest">Ver novedades</a>

<br>

<img src="assets/readme/inicio.png" width="820" alt="Inicio de Parlanda: los grupos a la izquierda, y a la derecha quién está conectado y los subgrupos">

</div>

## Cómo empezar

1. Descarga `Parlanda.exe` y ábrelo con doble clic.
2. Escribe tu nombre, crea una sala y pásales el código a tus amigos.
3. Ellos pegan el código y entran.

> **Si aparece un aviso azul:** la primera vez, Windows puede mostrar "Windows protegió su PC", porque la app no tiene un certificado comercial. Se abre con "Más información" y después "Ejecutar de todas formas".

## Qué ofrece

- Se entra con un código de 10 caracteres. No hay registro.
- Salas temporales y grupos permanentes, con subgrupos y administradores. Hasta 10 personas, o 50 en un grupo de Educación.
- Pantalla o ventana a 60 FPS con su sonido, codificada por la tarjeta de video.
- Cámara, chat privado temporal y voz privada con una persona.
- En una clase, pizarra para quien la da, en una hoja vacía o encima de la pantalla que comparte, y botón para levantar la mano.
- El chat vive solo en memoria: se borra al terminar.

<div align="center">
<br>
<img src="assets/readme/clase.png" width="820" alt="Una clase de Parlanda con 50 personas en tarjetas">
<br>
<sub>Un grupo de Educación con 50 personas simuladas</sub>
</div>

## Privacidad y límites

- Los participantes se conectan entre sí con [iroh](https://www.iroh.computer/), con cifrado de extremo a extremo. Quienes comparten una sala pueden ver la dirección IP de los demás.
- Si la conexión directa no es posible, los datos cifrados pasan por los relays públicos de iroh. También se usan sus servicios para encontrar a los demás.
- El código es la llave de la sala: quien lo tenga puede entrar. Al sacar a alguien de un grupo, quien lo fundó puede además cambiar el código.
- **No tuvo una auditoría de seguridad independiente.** No la uses para algo donde una falla sea grave.

## Compilar

Hecha en Rust. Hace falta Rust estable y Visual Studio Build Tools 2022 con C++ y CMake. Si CMake está en otra carpeta, define la variable de entorno `CMAKE`.

```
cargo test
cargo build --release --bin parlanda
```

El programa queda en `target\release\parlanda.exe`.

Las actualizaciones entre amigos solo se aceptan con la firma de quien publica. Una copia compilada por ti funciona, pero no se reparte sola. Para publicar tu propia versión, borra `assets/firma.pub` y ejecuta dos veces `cargo run --bin firmar`, compilando la app entre una y otra. La primera crea tu clave en `firma.key`: no la compartas ni la subas.

## Licencia

[GPL-3.0](LICENSE). Las librerías que usa conservan las suyas: están en [LICENCIAS.txt](LICENCIAS.txt), que también va dentro del programa, en "Licencias". Al cambiar una librería hay que repetir `python assets/licencias.py`.
