      * One order: who it is for, how it is paid, and its lines.
       01  ORDER-REC.
           05  ORDER-ID            PIC 9(8) COMP.
           05  ORDER-DATE          PIC 9(8).
           05  CUSTOMER.
               10  CUST-NAME       PIC X(20).
               10  COUNTRY         PIC XX.
           05  TOTAL               PIC S9(7)V99 COMP-3.
           05  DISCOUNT            PIC SV999.
           05  WEIGHT              COMP-1.
           05  PAY-TYPE            PIC X.
               88  PAY-BY-CARD     VALUE 'C'.
               88  PAY-BY-TRANSFER VALUE 'T'.
           05  CARD-DETAIL.
               10  CARD-LAST-4     PIC 9(4).
               10  CARD-EXPIRES    PIC 9(4).
               10  FILLER          PIC X(4).
           05  TRANSFER-DETAIL REDEFINES CARD-DETAIL.
               10  BANK-CODE       PIC X(8).
               10  TRANSFER-REF    PIC S9(7) COMP-3.
           05  LINE-COUNT          PIC S9(4) COMP.
           05  LINES-T OCCURS 0 TO 20 TIMES DEPENDING ON LINE-COUNT.
               10  SKU             PIC X(6).
               10  QTY             PIC S9(3).
               10  PRICE           PIC S9(5)V99 COMP-3.
